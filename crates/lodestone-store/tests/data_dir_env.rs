#![allow(clippy::unwrap_used)] // tests
//! `LODESTONE_DATA_DIR` handling, exercised through a real environment variable.
//! `std::env::set_var` is unsafe (and denied workspace-wide), so the test re-runs
//! itself as a child process with the variable set.

use lodestone_store::{DATA_DIR_ENV, DataDirs};
use std::process::Command;

#[test]
fn env_override_is_honoured() {
    if let Some(expected) = std::env::var_os("LODESTONE_TEST_EXPECT_ROOT") {
        let dirs = DataDirs::resolve().unwrap();
        assert_eq!(dirs.root, std::path::PathBuf::from(expected));
        assert_eq!(dirs.store(), dirs.root.join("store"));
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("custom-data");
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "env_override_is_honoured", "--test-threads=1"])
        .env(DATA_DIR_ENV, &root)
        .env("LODESTONE_TEST_EXPECT_ROOT", &root)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn default_is_platform_dir_not_a_temp_path() {
    // Only inspects the path; nothing is created.
    if std::env::var_os(DATA_DIR_ENV).is_some() {
        return;
    }
    let root = DataDirs::resolve().unwrap().root;
    let s = root.to_string_lossy().to_lowercase();
    assert!(s.contains("lodestone"), "{s}");
    #[cfg(target_os = "macos")]
    assert!(s.contains("library/application support"), "{s}");
}
