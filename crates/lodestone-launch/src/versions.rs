//! The version manifest and version JSONs, cached under `versions/`.

use lodestone_meta::{VERSION_MANIFEST_URL, VersionJson, VersionManifest};
use lodestone_net::{Download, DownloadManager, HttpClient};
use lodestone_store::{DataDirs, atomic_write_async, hash_file};
use lodestone_types::{Error, HashAlgo, Hashes, ProgressSink, Result};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// File name of the cached manifest under `versions/`.
pub const MANIFEST_FILE: &str = "version_manifest_v2.json";

/// Longest `inheritsFrom` chain followed before giving up (real chains are 1–2 deep).
const MAX_INHERITS_DEPTH: usize = 8;

/// Fetches and caches Mojang's version manifest and version JSONs.
///
/// Files live in the shared `versions/` directory and are only ever replaced atomically by
/// verified content, so concurrent callers (two instances installing, UI and CLI) are safe.
#[derive(Debug, Clone)]
pub struct VersionService {
    dirs: DataDirs,
    downloads: DownloadManager,
    manifest_url: String,
}

impl VersionService {
    pub fn new(dirs: DataDirs, downloads: DownloadManager) -> Self {
        Self {
            dirs,
            downloads,
            manifest_url: VERSION_MANIFEST_URL.to_owned(),
        }
    }

    /// Fetch the manifest from somewhere else (tests).
    #[must_use]
    pub fn with_manifest_url(mut self, url: impl Into<String>) -> Self {
        self.manifest_url = url.into();
        self
    }

    pub fn dirs(&self) -> &DataDirs {
        &self.dirs
    }

    pub fn downloads(&self) -> &DownloadManager {
        &self.downloads
    }

    fn http(&self) -> &HttpClient {
        self.downloads.client()
    }

    fn manifest_path(&self) -> PathBuf {
        self.dirs.versions().join(MANIFEST_FILE)
    }

    /// `versions/<id>/<id>.json`.
    pub fn json_path(&self, id: &str) -> Result<PathBuf> {
        check_id(id)?;
        Ok(self.dirs.versions().join(id).join(format!("{id}.json")))
    }

    /// The manifest, from `versions/version_manifest_v2.json` when that is younger than
    /// `max_age`, otherwise from the network (and cached). If the network fails, a stale cached
    /// copy is used rather than failing.
    pub async fn manifest(&self, max_age: Duration) -> Result<VersionManifest> {
        let path = self.manifest_path();
        let cached = read_cached(&path).await;
        if let Some((bytes, modified)) = &cached
            && age(*modified) <= max_age
            && let Ok(m) = VersionManifest::parse(bytes)
        {
            return Ok(m);
        }
        match self.fetch_manifest(&path).await {
            Ok(m) => Ok(m),
            Err(err) => match cached.and_then(|(b, _)| VersionManifest::parse(&b).ok()) {
                Some(stale) => {
                    tracing::warn!(%err, "could not refresh the version manifest; using the cached copy");
                    Ok(stale)
                }
                None => Err(err),
            },
        }
    }

    /// The cached manifest only, whatever its age (no network).
    pub async fn cached_manifest(&self) -> Option<VersionManifest> {
        let (bytes, _) = read_cached(&self.manifest_path()).await?;
        VersionManifest::parse(&bytes).ok()
    }

    async fn fetch_manifest(&self, path: &Path) -> Result<VersionManifest> {
        let bytes = self.http().get_bytes(&self.manifest_url).await?;
        // Parse before caching: never replace a good cache with garbage.
        let manifest = VersionManifest::parse(&bytes)?;
        atomic_write_async(path, bytes.to_vec()).await?;
        Ok(manifest)
    }

    /// The version JSON for `id`, with its `inheritsFrom` chain merged in.
    ///
    /// Each JSON in the chain comes from `versions/<id>/<id>.json` when present (and, for ids
    /// in the manifest, matching the manifest's sha1), otherwise it is downloaded from the URL
    /// the manifest lists, verified against its sha1 and cached. Ids that are not in the
    /// manifest (loader profiles) must already be on disk.
    pub async fn resolve(&self, id: &str) -> Result<VersionJson> {
        let mut chain = vec![self.load_one(id).await?];
        while let Some(parent) = chain.last().and_then(|v| v.inherits_from.clone()) {
            if chain.len() >= MAX_INHERITS_DEPTH || chain.iter().any(|v| v.id == parent) {
                return Err(Error::parse(
                    format!("version {id}"),
                    format!("inheritsFrom chain loops or is too deep at `{parent}`"),
                ));
            }
            chain.push(self.load_one(parent.as_str()).await?);
        }
        let mut merged = chain
            .pop()
            .ok_or_else(|| Error::other("empty version chain"))?;
        while let Some(child) = chain.pop() {
            merged = child.merge_inherits(merged);
        }
        Ok(merged)
    }

    /// One JSON, without merging.
    async fn load_one(&self, id: &str) -> Result<VersionJson> {
        let path = self.json_path(id)?;
        let on_disk = is_file(&path).await;
        // Prefer the cached manifest so a launch with everything on disk needs no network.
        let mut manifest = self.cached_manifest().await;
        if manifest.as_ref().and_then(|m| m.find(id)).is_none() && !on_disk {
            manifest = Some(self.manifest(Duration::ZERO).await?);
        }
        let entry = manifest.as_ref().and_then(|m| m.find(id)).cloned();

        match entry {
            Some(entry) => {
                let expected = Hashes::sha1(&entry.sha1);
                if !local_matches(&path, &expected).await {
                    self.downloads
                        .download_one(
                            Download {
                                url: entry.url.clone(),
                                dest: path.clone(),
                                hashes: expected,
                                size: None,
                            },
                            &ProgressSink::noop(),
                        )
                        .await?;
                }
            }
            None if on_disk => {}
            None => {
                return Err(Error::NotFound(format!(
                    "Minecraft version `{id}` is not in the version manifest"
                )));
            }
        }
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| Error::io(&path, e))?;
        VersionJson::parse(&bytes)
    }
}

/// Version ids become directory names: refuse anything that could escape `versions/`.
fn check_id(id: &str) -> Result<()> {
    let bad = id.is_empty()
        || id == "."
        || id == ".."
        || id.contains(['/', '\\', '\0'])
        || id.starts_with('.');
    if bad {
        return Err(Error::Unsupported(format!("invalid version id `{id}`")));
    }
    Ok(())
}

async fn read_cached(path: &Path) -> Option<(Vec<u8>, SystemTime)> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let bytes = tokio::fs::read(path).await.ok()?;
    Some((bytes, modified))
}

async fn is_file(path: &Path) -> bool {
    tokio::fs::metadata(path).await.is_ok_and(|m| m.is_file())
}

fn age(modified: SystemTime) -> Duration {
    SystemTime::now()
        .duration_since(modified)
        .unwrap_or(Duration::ZERO)
}

async fn local_matches(path: &Path, expected: &Hashes) -> bool {
    let path = path.to_path_buf();
    let expected = expected.clone();
    tokio::task::spawn_blocking(move || {
        path.is_file()
            && hash_file(&path, &[HashAlgo::Sha1]).is_ok_and(|h| {
                lodestone_store::verify_hashes("version JSON", &expected, &h).is_ok()
            })
    })
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_cannot_escape() {
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", ".hidden"] {
            assert!(check_id(bad).is_err(), "{bad:?}");
        }
        for good in [
            "1.21.1",
            "26.1",
            "24w14a",
            "fabric-loader-0.16.9-1.21.1",
            "1.7.10",
        ] {
            check_id(good).unwrap();
        }
    }
}
