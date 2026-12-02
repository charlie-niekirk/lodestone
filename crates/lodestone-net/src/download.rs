//! Concurrent, verified file downloads.

use crate::client::{Failure, HttpClient, network_failure};
use futures::stream::{FuturesUnordered, StreamExt};
use lodestone_store::{MultiHasher, hash_file, unique_suffix, verify_hashes};
use lodestone_types::{Error, HashAlgo, Hashes, ProgressSink, Result};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

/// One file to fetch.
#[derive(Debug, Clone)]
pub struct Download {
    pub url: String,
    pub dest: PathBuf,
    /// Every cryptographic hash given is verified. May be empty (then only `size`,
    /// if known, is checked).
    pub hashes: Hashes,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
pub struct DownloadLimits {
    /// Concurrent downloads overall.
    pub total: usize,
    /// Concurrent downloads per `host:port`.
    pub per_host: usize,
    /// Extra attempts after the first for transient failures.
    pub retries: u32,
    /// First backoff delay; doubles per retry (capped at 8 s) with jitter.
    pub backoff_base: Duration,
}

impl Default for DownloadLimits {
    fn default() -> Self {
        Self {
            total: 16,
            per_host: 6,
            retries: 4,
            backoff_base: Duration::from_millis(250),
        }
    }
}

/// Outcome of [`DownloadManager::download_all`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DownloadReport {
    /// Files fetched from the network.
    pub downloaded: usize,
    /// Files already present and verified.
    pub skipped: usize,
    /// Bytes received over the network (including bytes of failed attempts).
    pub bytes: u64,
}

const MAX_BACKOFF: Duration = Duration::from_secs(8);
/// One tick emits two events (`Bytes` + `Items`), so 100 ms keeps us at ≤ 20 events/s.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

struct Inner {
    client: HttpClient,
    limits: DownloadLimits,
    global: Semaphore,
    hosts: Mutex<HashMap<String, Arc<Semaphore>>>,
}

#[derive(Clone)]
pub struct DownloadManager {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for DownloadManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadManager")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

enum Outcome {
    Skipped,
    Downloaded,
}

/// Aggregate progress for one `download_all` call.
struct Tracker<'a> {
    sink: &'a ProgressSink,
    total_items: u64,
    total_bytes: Option<u64>,
    bytes: AtomicU64,
    items: AtomicU64,
    network_bytes: AtomicU64,
    last_emit: Mutex<Option<Instant>>,
}

impl<'a> Tracker<'a> {
    fn new(sink: &'a ProgressSink, items: &[Download]) -> Self {
        // Unknown if any size is unknown (or the sum overflows).
        let total_bytes = items
            .iter()
            .try_fold(0u64, |acc, i| acc.checked_add(i.size?))
            .filter(|_| !items.is_empty());
        Self {
            sink,
            total_items: items.len() as u64,
            total_bytes,
            bytes: AtomicU64::new(0),
            items: AtomicU64::new(0),
            network_bytes: AtomicU64::new(0),
            last_emit: Mutex::new(None),
        }
    }

    /// Emit current totals as one tick (`Bytes` then `Items`), at most every
    /// [`PROGRESS_INTERVAL`] unless `force` (used only for the first and last tick).
    /// Values are read under the lock so emitted events are monotonic, and `done`
    /// never exceeds `total` (retries or a misreported size cannot overshoot).
    fn emit(&self, force: bool) {
        let mut last = self
            .last_emit
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !force && last.is_some_and(|t| t.elapsed() < PROGRESS_INTERVAL) {
            return;
        }
        *last = Some(Instant::now());
        let mut bytes = self.bytes.load(Ordering::Relaxed);
        if let Some(total) = self.total_bytes {
            bytes = bytes.min(total);
        }
        let items = self.items.load(Ordering::Relaxed).min(self.total_items);
        self.sink.bytes(bytes, self.total_bytes);
        self.sink.items(items, self.total_items);
    }

    fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
        self.emit(false);
    }

    fn item_done(&self) {
        self.items.fetch_add(1, Ordering::Relaxed);
        self.emit(false);
    }
}

/// Unique per attempt, so concurrent downloads of the same `dest` (two jobs, UI + CLI,
/// two processes) never share or delete each other's partial file; only the final
/// rename is shared, and it replaces `dest` with identical verified content.
fn part_path(dest: &Path) -> PathBuf {
    let mut name: OsString = dest.file_name().map(OsString::from).unwrap_or_default();
    name.push(format!(".part-{}", unique_suffix()));
    dest.with_file_name(name)
}

/// Removes the partial file when dropped, including when the download future is
/// dropped (cancellation), unless the file was renamed into place.
struct PartGuard(Option<PathBuf>);

impl PartGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn algos_for(hashes: &Hashes) -> Vec<HashAlgo> {
    let mut v = Vec::new();
    if hashes.sha1.is_some() {
        v.push(HashAlgo::Sha1);
    }
    if hashes.sha256.is_some() {
        v.push(HashAlgo::Sha256);
    }
    if hashes.sha512.is_some() {
        v.push(HashAlgo::Sha512);
    }
    v
}

fn host_key(url: &str) -> Result<String> {
    let parsed = url::Url::parse(url).map_err(|e| Error::parse(url, e))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| Error::parse(url, "URL has no host"))?;
    match parsed.port_or_known_default() {
        Some(port) => Ok(format!("{host}:{port}")),
        None => Ok(host.to_owned()),
    }
}

/// Random fraction in [0, 1) without pulling in a RNG crate.
fn random_fraction() -> f64 {
    let bits = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

impl DownloadManager {
    pub fn new(client: HttpClient, limits: DownloadLimits) -> Self {
        let limits = DownloadLimits {
            total: limits.total.max(1),
            per_host: limits.per_host.max(1),
            ..limits
        };
        Self {
            inner: Arc::new(Inner {
                client,
                global: Semaphore::new(limits.total),
                limits,
                hosts: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn client(&self) -> &HttpClient {
        &self.inner.client
    }

    /// Download everything, concurrently within the limits.
    ///
    /// * Files already at `dest` with matching hashes (or, with no hashes, the
    ///   expected size) are skipped.
    /// * Data goes to a unique `<dest>.part-*` file, every hash is verified, then it is renamed.
    /// * Transient failures (network, 5xx/429, hash mismatch) are retried with
    ///   exponential backoff and jitter; anything else fails immediately.
    /// * Emits `Bytes` (aggregate) and `Items` events, at most ~20 per second, plus
    ///   a final pair when everything is done (first and last ticks are not throttled).
    ///   It does **not** emit `Stage`: the
    ///   caller names the phase.
    /// * The first failure aborts the rest; dropping the returned future cancels all
    ///   in-flight downloads. Either way their partial files are removed; `dest` is only
    ///   ever replaced by a fully verified file.
    ///
    /// Items sharing a `dest` are fetched once (the first wins). Separate calls (or
    /// processes) that target the same `dest` concurrently are safe: each writes its own
    /// unique partial file and the verified results replace each other atomically.
    pub async fn download_all(
        &self,
        items: Vec<Download>,
        progress: &ProgressSink,
    ) -> Result<DownloadReport> {
        let mut seen = HashSet::new();
        let items: Vec<Download> = items
            .into_iter()
            .filter(|i| seen.insert(i.dest.clone()))
            .collect();

        let tracker = Tracker::new(progress, &items);
        tracker.emit(true);

        let mut report = DownloadReport::default();
        let mut pending: FuturesUnordered<_> = items
            .into_iter()
            .map(|item| self.process(item, &tracker))
            .collect();
        // Returning early drops `pending`, cancelling everything still running.
        while let Some(outcome) = pending.next().await {
            match outcome? {
                Outcome::Skipped => report.skipped += 1,
                Outcome::Downloaded => report.downloaded += 1,
            }
            tracker.item_done();
        }
        report.bytes = tracker.network_bytes.load(Ordering::Relaxed);
        tracker.emit(true);
        Ok(report)
    }

    /// [`download_all`](Self::download_all) for a single file.
    pub async fn download_one(&self, item: Download, progress: &ProgressSink) -> Result<()> {
        self.download_all(vec![item], progress).await.map(|_| ())
    }

    fn host_semaphore(&self, key: &str) -> Arc<Semaphore> {
        let mut hosts = self
            .inner
            .hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        hosts
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(self.inner.limits.per_host)))
            .clone()
    }

    async fn process(&self, item: Download, tracker: &Tracker<'_>) -> Result<Outcome> {
        let host = self.host_semaphore(&host_key(&item.url)?);
        // Host first, then global, so a busy host never hogs global slots while waiting.
        let _host_permit = host
            .acquire_owned()
            .await
            .map_err(|_| Error::other("download manager closed"))?;
        let _global_permit = self
            .inner
            .global
            .acquire()
            .await
            .map_err(|_| Error::other("download manager closed"))?;

        if let Some(bytes) = already_present(&item).await {
            tracker.add_bytes(bytes);
            return Ok(Outcome::Skipped);
        }

        let mut counted = 0u64; // high-water mark of bytes reported for this item
        let mut attempt = 0u32;
        loop {
            match self.attempt(&item, tracker, &mut counted).await {
                Ok(()) => return Ok(Outcome::Downloaded),
                Err(f) if f.retry && attempt < self.inner.limits.retries => {
                    let delay = self.backoff(attempt);
                    tracing::warn!(url = %item.url, attempt = attempt + 1, ?delay, "download failed, retrying: {}", f.error);
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Err(f) => return Err(f.error),
            }
        }
    }

    fn backoff(&self, attempt: u32) -> Duration {
        let base = self.inner.limits.backoff_base;
        let exp = base.saturating_mul(1u32.checked_shl(attempt).unwrap_or(u32::MAX));
        exp.min(MAX_BACKOFF).mul_f64(0.5 + 0.5 * random_fraction())
    }

    /// One try: fetch to a unique `.part-*` file, verify, fsync, rename. The partial
    /// file is removed on failure and on cancellation.
    async fn attempt(
        &self,
        item: &Download,
        tracker: &Tracker<'_>,
        counted: &mut u64,
    ) -> std::result::Result<(), Failure> {
        if let Some(parent) = item.dest.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| Error::io(parent, e))?;
        }
        let mut resp = self.inner.client.get_stream(&item.url).await?;
        let part = part_path(&item.dest);
        // Declared before the file so the handle closes first when unwinding (Windows).
        let mut guard = PartGuard(Some(part.clone()));
        let mut file = tokio::fs::File::create(&part)
            .await
            .map_err(|e| Error::io(&part, e))?;
        let mut hasher = MultiHasher::for_expected(&item.hashes, &[]);
        let mut received = 0u64;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| network_failure(&item.url, e))?
        {
            hasher.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|e| Error::io(&part, e))?;
            let len = chunk.len() as u64;
            received += len;
            tracker.network_bytes.fetch_add(len, Ordering::Relaxed);
            if received > *counted {
                tracker.add_bytes(received - *counted);
                *counted = received;
            }
        }
        file.flush().await.map_err(|e| Error::io(&part, e))?;
        // Durable before it becomes visible under its final name.
        file.sync_all().await.map_err(|e| Error::io(&part, e))?;
        drop(file);

        let what = item.dest.display().to_string();
        if let Some(expected) = item.size.filter(|s| *s != received) {
            return Err(Error::HashMismatch {
                what: format!("{what} (size)"),
                expected: expected.to_string(),
                actual: received.to_string(),
            }
            .into());
        }
        verify_hashes(&what, &item.hashes, &hasher.finalize())?;
        tokio::fs::rename(&part, &item.dest)
            .await
            .map_err(|e| Error::io(&item.dest, e))?;
        guard.disarm();
        Ok(())
    }
}

/// If `dest` already holds the wanted file, return its size.
async fn already_present(item: &Download) -> Option<u64> {
    let dest = item.dest.clone();
    let hashes = item.hashes.clone();
    let size = item.size;
    tokio::task::spawn_blocking(move || {
        let meta = std::fs::metadata(&dest).ok().filter(|m| m.is_file())?;
        if size.is_some_and(|s| s != meta.len()) {
            return None;
        }
        let algos = algos_for(&hashes);
        if algos.is_empty() {
            // Nothing to verify against but the size; require it.
            return size.map(|_| meta.len());
        }
        let actual = hash_file(&dest, &algos).ok()?;
        verify_hashes("existing file", &hashes, &actual)
            .ok()
            .map(|_| meta.len())
    })
    .await
    .ok()
    .flatten()
}
