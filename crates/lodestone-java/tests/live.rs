#![cfg(feature = "live-tests")]
#![allow(clippy::unwrap_used)]
//! Real downloads from Mojang and Adoptium into a temp data dir. Manual:
//! `cargo test -p lodestone-java --features live-tests -- --ignored --nocapture`

use lodestone_java::{JavaRequirement, JavaSource, RuntimeManager, discover_with};
use lodestone_net::{DownloadLimits, DownloadManager, HttpClient};
use lodestone_store::DataDirs;
use lodestone_types::{Arch, ProgressSink};

fn manager(tmp: &tempfile::TempDir) -> (RuntimeManager, DataDirs) {
    let dirs = DataDirs::at(tmp.path().join("data"));
    let http = HttpClient::new().unwrap();
    let downloads = DownloadManager::new(http.clone(), DownloadLimits::default());
    (RuntimeManager::new(dirs.clone(), http, downloads), dirs)
}

#[tokio::test]
#[ignore = "downloads ~60 MB from Mojang"]
async fn mojang_runtime_for_this_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let (m, dirs) = manager(&tmp);
    let req = JavaRequirement {
        major: 21,
        component: Some("java-runtime-delta".into()),
    };
    let i = m
        .ensure(&req, Arch::current(), &ProgressSink::noop())
        .await
        .unwrap();
    println!("{i:#?}");
    assert!(i.major >= 21);
    assert!(matches!(i.source, JavaSource::Mojang { .. }));
    let found = discover_with(&dirs, &Default::default()).await;
    assert!(found.iter().any(|f| f.java == i.java));
}

#[tokio::test]
#[ignore = "downloads ~50 MB from Adoptium"]
async fn temurin_runtime_for_this_machine() {
    let tmp = tempfile::tempdir().unwrap();
    let (m, _) = manager(&tmp);
    let i = m
        .install_adoptium(17, Arch::current(), &ProgressSink::noop())
        .await
        .unwrap();
    println!("{i:#?}");
    assert_eq!(i.major, 17);
    assert_eq!(i.source, JavaSource::Adoptium);
}

#[tokio::test]
#[ignore = "downloads from Mojang; needs Rosetta on Apple Silicon"]
async fn legacy_runtime_uses_the_intel_build_where_mojang_has_no_arm_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (m, _) = manager(&tmp);
    let req = JavaRequirement {
        major: 8,
        component: Some("jre-legacy".into()),
    };
    let i = m
        .ensure(&req, Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap();
    println!("{i:#?}");
    assert_eq!((i.major, i.arch), (8, Arch::X86_64));
}
