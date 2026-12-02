#![allow(clippy::unwrap_used)] // tests
//! Download manager behaviour against a mock server. No real network, no real data dirs.

use lodestone_net::{Download, DownloadLimits, DownloadManager, HttpClient};
use lodestone_store::hash_file;
use lodestone_types::{Error, HashAlgo, Hashes, JobId, ProgressEvent, ProgressKind, ProgressSink};
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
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
        .filter(|n| n.contains(".part"))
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

// ---------------------------------------------------------------------------
// Raw TCP server: exact control over what is sent and when, and accurate
// in-flight counting (wiremock can only delay the whole response).
// ---------------------------------------------------------------------------

async fn read_request_path(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let line = String::from_utf8_lossy(&buf).lines().next()?.to_owned();
    line.split_whitespace().nth(1).map(str::to_owned)
}

/// Serves each connection with `handler(path, stream)` (one request per connection).
async fn raw_server<H, Fut>(handler: H) -> String
where
    H: Fn(String, TcpStream) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let handler = handler.clone();
            tokio::spawn(async move {
                if let Some(path) = read_request_path(&mut stream).await {
                    handler(path, stream).await;
                }
            });
        }
    });
    base
}

async fn send_head(stream: &mut TcpStream, content_length: usize) {
    let head =
        format!("HTTP/1.1 200 OK\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
}

async fn send_full(stream: &mut TcpStream, body: &[u8]) {
    send_head(stream, body.len()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.shutdown().await;
}

#[derive(Default)]
struct Gauge {
    current: AtomicUsize,
    max: AtomicUsize,
}

/// Server that holds every request for `delay` while counting requests in flight.
async fn gauge_server(delay: Duration) -> (String, Arc<Gauge>) {
    let gauge = Arc::new(Gauge::default());
    let g = gauge.clone();
    let base = raw_server(move |_path, mut stream| {
        let g = g.clone();
        async move {
            let now = g.current.fetch_add(1, Ordering::SeqCst) + 1;
            g.max.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(delay).await;
            // Decrement before replying so the count can only under-report.
            g.current.fetch_sub(1, Ordering::SeqCst);
            send_full(&mut stream, BODY).await;
        }
    })
    .await;
    (base, gauge)
}

fn raw_items(base: &str, dir: &Path, n: usize) -> Vec<Download> {
    (0..n)
        .map(|i| Download {
            url: format!("{base}/f{i}"),
            dest: dir.join(format!("{}-f{i}", base.rsplit(':').next().unwrap())),
            hashes: sha1_of(BODY),
            size: Some(BODY.len() as u64),
        })
        .collect()
}

async fn max_in_flight(limits: DownloadLimits) -> usize {
    let (base, gauge) = gauge_server(Duration::from_millis(200)).await;
    let tmp = tempfile::tempdir().unwrap();
    let report = manager(limits)
        .download_all(raw_items(&base, tmp.path(), 8), &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(report.downloaded, 8);
    gauge.max.load(Ordering::SeqCst)
}

#[tokio::test]
async fn per_host_limit_is_respected() {
    let limits = DownloadLimits {
        total: 16,
        per_host: 2,
        ..fast(0)
    };
    // The limit is reached (concurrency is real) and never exceeded.
    assert_eq!(max_in_flight(limits).await, 2);
    // Control: without the per-host limit the same workload goes wider.
    let wide = DownloadLimits {
        per_host: 8,
        ..limits
    };
    assert!(max_in_flight(wide).await > 2);
}

#[tokio::test]
async fn total_limit_is_respected() {
    let limits = DownloadLimits {
        total: 3,
        per_host: 8,
        ..fast(0)
    };
    assert_eq!(max_in_flight(limits).await, 3);
}

#[tokio::test]
async fn per_host_limit_does_not_throttle_other_hosts() {
    let (slow, slow_gauge) = gauge_server(Duration::from_millis(400)).await;
    let (quick, quick_gauge) = gauge_server(Duration::ZERO).await;
    let tmp = tempfile::tempdir().unwrap();
    let mgr = manager(DownloadLimits {
        total: 16,
        per_host: 1,
        ..fast(0)
    });
    let sink = ProgressSink::noop();
    // Host `slow` needs 2 x 400 ms serially; host `quick` must not wait for it.
    let slow_fut = mgr.download_all(raw_items(&slow, tmp.path(), 2), &sink);
    let quick_fut = async {
        let start = Instant::now();
        mgr.download_all(raw_items(&quick, tmp.path(), 3), &sink)
            .await
            .unwrap();
        start.elapsed()
    };
    let (slow_res, quick_elapsed) = tokio::join!(slow_fut, quick_fut);
    slow_res.unwrap();
    assert!(
        quick_elapsed < Duration::from_millis(300),
        "quick host waited {quick_elapsed:?}"
    );
    assert_eq!(slow_gauge.max.load(Ordering::SeqCst), 1);
    assert_eq!(quick_gauge.max.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_downloads_of_the_same_dest_do_not_corrupt_each_other() {
    // Each response is split in two with a pause, so both writers are mid-file together.
    let body: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let served = body.clone();
    let base = raw_server(move |_path, mut stream| {
        let body = served.clone();
        async move {
            send_head(&mut stream, body.len()).await;
            let half = body.len() / 2;
            stream.write_all(&body[..half]).await.unwrap();
            stream.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = stream.write_all(&body[half..]).await;
            let _ = stream.shutdown().await;
        }
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("shared/lib.jar");
    let make = || Download {
        url: format!("{base}/lib.jar"),
        dest: dest.clone(),
        hashes: sha1_of(&body),
        size: Some(body.len() as u64),
    };
    let (m1, m2) = (manager(fast(0)), manager(fast(0)));
    let sink = ProgressSink::noop();
    let (a, b, c) = tokio::join!(
        m1.download_all(vec![make()], &sink),
        m1.download_all(vec![make()], &sink),
        m2.download_all(vec![make()], &sink),
    );
    a.unwrap();
    b.unwrap();
    c.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), body);
    assert!(leftover_parts(dest.parent().unwrap()).is_empty());
}

#[tokio::test]
async fn dropping_mid_body_removes_the_partial_file() {
    // Headers and the first 10 of 100 bytes arrive, then the server stalls.
    let base = raw_server(|_path, mut stream| async move {
        send_head(&mut stream, 100).await;
        stream.write_all(&[7u8; 10]).await.unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
    })
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("stall.bin");
    let mgr = manager(fast(0));
    let sink = ProgressSink::noop();
    let fut = mgr.download_one(
        Download {
            url: format!("{base}/stall"),
            dest: dest.clone(),
            hashes: Hashes::default(),
            size: Some(100),
        },
        &sink,
    );
    let mut fut = Box::pin(fut); // owned, so `drop(fut)` really drops the future
    tokio::select! {
        r = &mut fut => panic!("finished unexpectedly: {r:?}"),
        _ = tokio::time::sleep(Duration::from_millis(500)) => {}
    }
    // Mid-download: the partial file exists but the final one does not.
    assert_eq!(leftover_parts(tmp.path()).len(), 1, "no partial file yet");
    assert!(!dest.exists());
    drop(fut);
    // Cancelled: the partial file is cleaned up and nothing was published.
    assert!(leftover_parts(tmp.path()).is_empty());
    assert!(!dest.exists());
}

#[tokio::test]
async fn size_mismatch_is_retried_then_reported() {
    let server = MockServer::start().await;
    Mock::given(path("/short"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(&BODY[..4]))
        .expect(3)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("short.bin");
    let dl = Download {
        url: format!("{}/short", server.uri()),
        dest: dest.clone(),
        hashes: Hashes::default(), // size is the only check
        size: Some(BODY.len() as u64),
    };
    let err = manager(fast(2))
        .download_one(dl, &ProgressSink::noop())
        .await
        .unwrap_err();
    match err {
        Error::HashMismatch { what, .. } => assert!(what.contains("(size)"), "{what}"),
        other => panic!("{other:?}"),
    }
    assert!(!dest.exists());
    assert!(leftover_parts(tmp.path()).is_empty());
}

#[tokio::test]
async fn existing_file_is_skipped_by_size_when_there_are_no_hashes() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1) // only the wrong-size file is fetched
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let right = tmp.path().join("right");
    let wrong = tmp.path().join("wrong");
    std::fs::write(&right, b"0123456789abcde").unwrap(); // 15 bytes, content not checked
    assert_eq!(right.metadata().unwrap().len(), BODY.len() as u64);
    std::fs::write(&wrong, b"short").unwrap();
    let mk = |route: &str, dest: &Path| Download {
        url: format!("{}{route}", server.uri()),
        dest: dest.to_path_buf(),
        hashes: Hashes::default(),
        size: Some(BODY.len() as u64),
    };
    let report = manager(fast(0))
        .download_all(
            vec![mk("/right", &right), mk("/wrong", &wrong)],
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert_eq!((report.downloaded, report.skipped), (1, 1));
    assert_eq!(std::fs::read(&wrong).unwrap(), BODY);
}

#[tokio::test]
async fn too_many_requests_is_retried() {
    let server = MockServer::start().await;
    Mock::given(path("/limited"))
        .respond_with(ResponseTemplate::new(429))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/limited"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("limited.bin");
    manager(fast(3))
        .download_one(
            item(&server, "/limited", &dest, BODY),
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), BODY);
}

#[tokio::test]
async fn progress_never_exceeds_totals_even_if_server_sends_extra() {
    let server = MockServer::start().await;
    Mock::given(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(&b"much longer than declared"[..]))
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let (sink, events) = recording_sink();
    let dl = Download {
        url: format!("{}/big", server.uri()),
        dest: tmp.path().join("big"),
        hashes: Hashes::default(),
        size: Some(5),
    };
    assert!(manager(fast(0)).download_one(dl, &sink).await.is_err());
    for e in events.lock().unwrap().iter() {
        if let ProgressKind::Bytes {
            done,
            total: Some(total),
        } = e.kind
        {
            assert!(done <= total, "{done} > {total}");
        }
    }
}
