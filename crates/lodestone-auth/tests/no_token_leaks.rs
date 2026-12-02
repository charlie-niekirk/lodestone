//! Tokens never appear in `Debug` output or `tracing` logs. Its own test binary:
//! `tracing` caches callsite interest per process, so a scoped subscriber in a
//! shared binary can miss events registered by tests running in parallel.
#![allow(clippy::unwrap_used)] // unwrap is fine in tests (CLAUDE.md)

mod common;

use common::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Captures formatted `tracing` output.
#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn tokens_never_in_debug_or_logs() {
    let logs = LogBuf::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let env = Env::new().await;
    env.mount_device_code().await;
    env.mount_device_token_success().await;
    env.mount_chain(MS_ACCESS, "entitlements.json", true).await;
    let prompt = env.manager.begin_device_code().await.unwrap();
    let prompt_debug = format!("{prompt:?}");
    let mut prompt = prompt;
    prompt.interval = Duration::from_millis(5);
    let account = env.manager.finish_device_code(prompt).await.unwrap();
    let identity = env.manager.launch_identity(&account.id).await.unwrap();
    let sign_in = env.manager.begin_browser().await.unwrap();

    let debug = format!(
        "{prompt_debug}\n{account:?}\n{identity:?}\n{:?}\n{sign_in:?}",
        env.manager
    );
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("signed in"),
        "expected sign-in log, got:\n{logs}"
    );
    for t in all_tokens() {
        assert!(!debug.contains(&t), "Debug output leaks {t}:\n{debug}");
        assert!(!logs.contains(&t), "logs leak {t}");
    }
    assert!(debug.contains("<redacted>"));
}
