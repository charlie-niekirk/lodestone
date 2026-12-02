#![allow(clippy::unwrap_used)] // tests
//! Download manager behaviour against a mock server. No real network, no real data dirs.

use lodestone_net::{Download, DownloadLimits, DownloadManager, HttpClient};
use lodestone_store::hash_file;
use lodestone_types::{Error, HashAlgo, Hashes, JobId, ProgressEvent, ProgressKind, ProgressSink};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const BODY: &[u8] = b"hello lodestone";

fn sha1_of(bytes: &[u8]) -> Hashes {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("f");
    std::fs::write(&p, bytes).unwrap();
    let h = hash_file(&p, &[HashAlgo::Sha1, HashAlgo::Sha512]).unwrap();
    Hashes {
        sha1: h.sha1,
        sha512: h.sha512,
        ..Default::default()
    }
}

fn manager(limits: DownloadLimits) -> DownloadManager {
    DownloadManager::new(HttpClient::new().unwrap(), limits)
}

fn fast(retries: u32) -> DownloadLimits {
    DownloadLimits {
        retries,
        backoff_base: Duration::from_millis(1),
        ..DownloadLimits::default()
    }
}

fn item(server: &MockServer, route: &str, dest: &Path, body: &[u8]) -> Download {
    Download {
        url: format!("{}{route}", server.uri()),
        dest: dest.to_path_buf(),
        hashes: sha1_of(body),
        size: Some(body.len() as u64),
    }
}

fn recording_sink() -> (ProgressSink, Arc<Mutex<Vec<ProgressEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let e2 = events.clone();
    (
        ProgressSink::new(JobId(1), move |e| e2.lock().unwrap().push(e)),
        events,
    )
}

fn leftover_parts(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".part"))
        .collect()
}

#[tokio::test]
async fn downloads_and_verifies() {
    let server = MockServer::start().await;
    Mock::given(path("/a"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("deep/dir/a.bin");
    let report = manager(fast(0))
        .download_all(
            vec![item(&server, "/a", &dest, BODY)],
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert_eq!((report.downloaded, report.skipped), (1, 0));
    assert_eq!(report.bytes, BODY.len() as u64);
    assert_eq!(std::fs::read(&dest).unwrap(), BODY);
    assert!(leftover_parts(dest.parent().unwrap()).is_empty());
}

#[tokio::test]
async fn skips_existing_files_with_matching_hash() {
    let server = MockServer::start().await;
    Mock::given(path("/a"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(path("/b"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    std::fs::write(&a, BODY).unwrap();
    std::fs::write(&b, b"stale and wrong").unwrap(); // present but different: re-downloaded
    let report = manager(fast(0))
        .download_all(
            vec![item(&server, "/a", &a, BODY), item(&server, "/b", &b, BODY)],
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert_eq!((report.downloaded, report.skipped), (1, 1));
    assert_eq!(std::fs::read(&b).unwrap(), BODY);
}

#[tokio::test]
async fn hash_mismatch_retries_then_errors() {
    let server = MockServer::start().await;
    Mock::given(path("/bad"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(&b"tampered!!!!!!!"[..]))
        .expect(3) // first try + 2 retries
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("bad.bin");
    let mut dl = item(&server, "/bad", &dest, BODY);
    dl.size = None; // exercise the hash path, not the size check
    let err = manager(fast(2))
        .download_one(dl, &ProgressSink::noop())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::HashMismatch { .. }), "{err:?}");
    assert!(!dest.exists());
    assert!(leftover_parts(tmp.path()).is_empty());
}

#[tokio::test]
async fn server_error_is_retried_until_success() {
    let server = MockServer::start().await;
    Mock::given(path("/flaky"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(path("/flaky"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("flaky.bin");
    manager(fast(4))
        .download_one(item(&server, "/flaky", &dest, BODY), &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), BODY);
}

#[tokio::test]
async fn persistent_503_gives_up_after_retries() {
    let server = MockServer::start().await;
    Mock::given(path("/down"))
        .respond_with(ResponseTemplate::new(503))
        .expect(3)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let err = manager(fast(2))
        .download_one(
            item(&server, "/down", &tmp.path().join("x"), BODY),
            &ProgressSink::noop(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        Error::Network {
            status: Some(503),
            ..
        }
    ));
}

#[tokio::test]
async fn not_found_fails_immediately_and_cancels_the_rest() {
    let server = MockServer::start().await;
    Mock::given(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1) // no retry
        .mount(&server)
        .await;
    Mock::given(path("/slow"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(BODY)
                .set_delay(Duration::from_secs(30)),
        )
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let err = manager(fast(4))
        .download_all(
            vec![
                item(&server, "/slow", &tmp.path().join("slow"), BODY),
                item(&server, "/missing", &tmp.path().join("missing"), BODY),
            ],
            &ProgressSink::noop(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        Error::Network {
            status: Some(404),
            ..
        }
    ));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "did not cancel the slow download"
    );
    assert!(!tmp.path().join("slow").exists());
    assert!(!tmp.path().join("missing").exists());
}

/// Records arrival times; each response is delayed so in-flight windows are known.
struct Recorder {
    arrivals: Arc<Mutex<Vec<Instant>>>,
    delay: Duration,
}

impl Respond for Recorder {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        self.arrivals.lock().unwrap().push(Instant::now());
        ResponseTemplate::new(200)
            .set_body_bytes(BODY)
            .set_delay(self.delay)
    }
}

/// Largest number of requests that arrived within `window` of each other.
fn max_overlap(arrivals: &[Instant], window: Duration) -> usize {
    arrivals
        .iter()
        .map(|t| {
            arrivals
                .iter()
                .filter(|o| **o >= *t && o.duration_since(*t) < window)
                .count()
        })
        .max()
        .unwrap_or(0)
}

async fn run_concurrency(per_host: usize) -> usize {
    const DELAY: Duration = Duration::from_millis(300);
    let server = MockServer::start().await;
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("GET"))
        .respond_with(Recorder {
            arrivals: arrivals.clone(),
            delay: DELAY,
        })
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let items = (0..8)
        .map(|i| {
            item(
                &server,
                &format!("/f{i}"),
                &tmp.path().join(format!("f{i}")),
                BODY,
            )
        })
        .collect();
    let limits = DownloadLimits {
        total: 16,
        per_host,
        ..fast(0)
    };
    let report = manager(limits)
        .download_all(items, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(report.downloaded, 8);
    let arrivals = arrivals.lock().unwrap().clone();
    assert_eq!(arrivals.len(), 8);
    // Every response lasts >= DELAY, so requests arriving within DELAY of each
    // other were in flight at the same moment. Use a margin under DELAY.
    max_overlap(&arrivals, DELAY - Duration::from_millis(50))
}

#[tokio::test]
async fn per_host_limit_is_respected() {
    assert!(run_concurrency(2).await <= 2);
    // Control: without the limit the same workload does overlap more, so the
    // assertion above is not vacuous.
    assert!(run_concurrency(8).await > 2);
}

#[tokio::test]
async fn total_limit_is_respected() {
    const DELAY: Duration = Duration::from_millis(300);
    let server = MockServer::start().await;
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("GET"))
        .respond_with(Recorder {
            arrivals: arrivals.clone(),
            delay: DELAY,
        })
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let items = (0..6)
        .map(|i| {
            item(
                &server,
                &format!("/f{i}"),
                &tmp.path().join(format!("f{i}")),
                BODY,
            )
        })
        .collect();
    let limits = DownloadLimits {
        total: 3,
        per_host: 6,
        ..fast(0)
    };
    manager(limits)
        .download_all(items, &ProgressSink::noop())
        .await
        .unwrap();
    let arrivals = arrivals.lock().unwrap().clone();
    assert!(max_overlap(&arrivals, DELAY - Duration::from_millis(50)) <= 3);
}

#[tokio::test]
async fn progress_is_monotonic_and_complete() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let n = 40usize;
    let items: Vec<_> = (0..n)
        .map(|i| {
            item(
                &server,
                &format!("/f{i}"),
                &tmp.path().join(format!("f{i}")),
                BODY,
            )
        })
        .collect();
    // One pre-existing file: skipped items still count towards progress.
    std::fs::write(tmp.path().join("f0"), BODY).unwrap();
    let (sink, events) = recording_sink();
    manager(fast(0)).download_all(items, &sink).await.unwrap();

    let events = events.lock().unwrap();
    let mut last_bytes = 0;
    let mut last_items = 0;
    let mut final_bytes = None;
    let mut final_items = None;
    for e in events.iter() {
        match &e.kind {
            ProgressKind::Bytes { done, total } => {
                assert!(*done >= last_bytes, "bytes went backwards");
                assert_eq!(*total, Some((n * BODY.len()) as u64));
                last_bytes = *done;
                final_bytes = Some(*done);
            }
            ProgressKind::Items { done, total } => {
                assert!(*done >= last_items, "items went backwards");
                assert_eq!(*total, n as u64);
                last_items = *done;
                final_items = Some(*done);
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    assert_eq!(final_bytes, Some((n * BODY.len()) as u64));
    assert_eq!(final_items, Some(n as u64));
    // Throttled: nowhere near two events per file.
    assert!(events.len() < n * 2, "{} events", events.len());
}

#[tokio::test]
async fn progress_stays_monotonic_across_retries() {
    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    struct Truncating(Arc<AtomicUsize>);
    impl Respond for Truncating {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_bytes(&BODY[..5]) // wrong content
            } else {
                ResponseTemplate::new(200).set_body_bytes(BODY)
            }
        }
    }
    Mock::given(method("GET"))
        .respond_with(Truncating(calls.clone()))
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let (sink, events) = recording_sink();
    manager(fast(2))
        .download_one(item(&server, "/x", &tmp.path().join("x"), BODY), &sink)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let dones: Vec<u64> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e.kind {
            ProgressKind::Bytes { done, .. } => Some(done),
            _ => None,
        })
        .collect();
    assert!(dones.windows(2).all(|w| w[0] <= w[1]), "{dones:?}");
    assert_eq!(*dones.last().unwrap(), BODY.len() as u64);
}

#[tokio::test]
async fn dropping_the_future_cancels_and_leaves_no_final_file() {
    let server = MockServer::start().await;
    Mock::given(path("/x"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(BODY)
                .set_delay(Duration::from_secs(30)),
        )
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("never.bin");
    let mgr = manager(fast(0));
    let sink = ProgressSink::noop();
    let fut = mgr.download_one(item(&server, "/x", &dest, BODY), &sink);
    let result = tokio::time::timeout(Duration::from_millis(300), fut).await;
    assert!(result.is_err(), "download should still have been running");
    assert!(!dest.exists());
    // The manager is still usable and its permits were released.
    Mock::given(path("/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .mount(&server)
        .await;
    let ok = tmp.path().join("ok.bin");
    mgr.download_one(item(&server, "/ok", &ok, BODY), &ProgressSink::noop())
        .await
        .unwrap();
}

#[tokio::test]
async fn invalid_urls_and_duplicate_destinations() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("same");
    let report = manager(fast(0))
        .download_all(
            vec![
                item(&server, "/a", &dest, BODY),
                item(&server, "/b", &dest, BODY),
            ],
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert_eq!(report.downloaded, 1);
    let bad = Download {
        url: "not a url".into(),
        dest: tmp.path().join("bad"),
        hashes: Hashes::default(),
        size: None,
    };
    let err = manager(fast(0))
        .download_one(bad, &ProgressSink::noop())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Parse { .. }));
}
