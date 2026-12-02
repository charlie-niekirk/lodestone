#![cfg(unix)] // the fake JVMs are shell scripts
#![allow(clippy::unwrap_used)]
//! `RuntimeManager` against a mock Mojang + Adoptium. Everything lands in a temp data dir.

mod common;

use common::*;
use lodestone_java::{JavaRequirement, JavaSource};
use lodestone_types::{Arch, Error, ProgressSink};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use wiremock::matchers::any;
use wiremock::{Mock, ResponseTemplate};

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn req(major: u32, component: Option<&str>) -> JavaRequirement {
    JavaRequirement {
        major,
        component: component.map(str::to_owned),
    }
}

/// No scratch directories may survive an install attempt.
fn assert_no_scratch(w: &World) {
    let leftovers: Vec<String> = std::fs::read_dir(w.dirs.java())
        .map(|rd| {
            rd.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
}

#[tokio::test]
async fn installs_files_dirs_links_and_the_executable_bit() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "17.0.8.1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    let (sink, events) = recording_sink();
    let install = w
        .manager(LINUX_X64)
        .install_mojang("java-runtime-gamma", Arch::X86_64, &sink)
        .await
        .unwrap();

    let root = w.dirs.java().join("java-runtime-gamma/linux");
    assert_eq!(install.java, root.join("bin/java"));
    assert_eq!(install.major, 17);
    assert_eq!(install.version, "17.0.8");
    assert_eq!(install.arch, Arch::X86_64);
    assert_eq!(
        install.source,
        JavaSource::Mojang {
            component: "java-runtime-gamma".into()
        }
    );
    assert_eq!(
        std::fs::canonicalize(&install.home).unwrap(),
        std::fs::canonicalize(&root).unwrap()
    );

    assert_eq!(mode(&root.join("bin/java")), 0o755);
    assert_eq!(mode(&root.join("bin/keytool")), 0o755);
    assert_eq!(
        mode(&root.join("lib/jvm.cfg")) & 0o111,
        0,
        "data files stay non-executable"
    );
    assert_eq!(std::fs::read(root.join("lib/jvm.cfg")).unwrap(), b"v1");
    assert!(root.join("conf").is_dir());
    // Links are created, not downloaded: a symlink with the manifest's target.
    let link = root.join("legal/LICENSE");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        Path::new("../lib/jvm.cfg")
    );
    assert_eq!(std::fs::read(&link).unwrap(), b"v1");
    // Raw downloads only; the lzma URL in the manifest is never requested.
    assert_eq!(w.requests_to("/lzma").await, 0);
    assert_no_scratch(&w);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(&e.kind, lodestone_types::ProgressKind::Stage { name } if name.contains("java-runtime-gamma")))
    );
}

#[tokio::test]
async fn a_corrupt_file_aborts_without_installing_anything() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    // Serve the wrong bytes for jvm.cfg (same length, so only the sha1 catches it).
    let good = sha1_hex(b"v1");
    Mock::given(wiremock::matchers::path(format!("/blob/{good}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"XX".to_vec()))
        .with_priority(1)
        .mount(&w.server)
        .await;
    let err = w
        .manager(LINUX_X64)
        .install_mojang("java-runtime-gamma", Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::HashMismatch { .. }), "{err}");
    assert!(!w.dirs.java().join("java-runtime-gamma/linux").exists());
    assert_no_scratch(&w);
}

#[tokio::test]
async fn a_tampered_manifest_is_rejected() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    // Replace the manifest after the index recorded its sha1.
    Mock::given(wiremock::matchers::path("/manifest/0.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"files":{}}"#))
        .with_priority(1)
        .mount(&w.server)
        .await;
    let err = w
        .manager(LINUX_X64)
        .install_mojang("java-runtime-gamma", Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::HashMismatch { .. }), "{err}");
    assert_no_scratch(&w);
}

#[tokio::test]
async fn escaping_manifest_paths_are_refused() {
    let w = World::new().await;
    let mut rt = Runtime::linux("17.0.8", "amd64", "v1");
    rt.files.push(("../escaped".into(), b"x".to_vec(), false));
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: rt,
    }])
    .await;
    let err = w
        .manager(LINUX_X64)
        .install_mojang("java-runtime-gamma", Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Parse { .. }), "{err}");
    assert!(!w.dirs.java().join("java-runtime-gamma/escaped").exists());
    assert_no_scratch(&w);
}

#[tokio::test]
async fn reinstall_replaces_an_interrupted_or_outdated_directory() {
    let w = World::new().await;
    let dest = w.dirs.java().join("java-runtime-gamma/linux");
    // An interrupted earlier install: files but no marker.
    std::fs::create_dir_all(dest.join("bin")).unwrap();
    std::fs::write(dest.join("bin/java"), "garbage").unwrap();
    std::fs::write(dest.join("stale"), "x").unwrap();
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "2",
        runtime: Runtime::linux("17.0.9", "amd64", "v2"),
    }])
    .await;
    let m = w.manager(LINUX_X64);
    let i = m
        .install_mojang("java-runtime-gamma", Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(i.version, "17.0.9");
    assert!(!dest.join("stale").exists());
    // Same version again: nothing is downloaded a second time.
    let blobs = w.requests_to("/blob").await;
    m.install_mojang("java-runtime-gamma", Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(w.requests_to("/blob").await, blobs);
}

#[tokio::test]
async fn macos_runtime_layout_is_found_generically() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "mac-os-arm64",
        component: "java-runtime-delta",
        version: "21",
        runtime: Runtime::mac("21.0.4", "aarch64", "m"),
    }])
    .await;
    let i = w
        .manager(MAC_ARM)
        .install_mojang("java-runtime-delta", Arch::Aarch64, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(
        i.java,
        w.dirs
            .java()
            .join("java-runtime-delta/mac-os-arm64/jre.bundle/Contents/Home/bin/java")
    );
    assert_eq!((i.major, i.arch), (21, Arch::Aarch64));
}

#[tokio::test]
async fn apple_silicon_missing_jre_legacy_uses_the_intel_runtime_under_rosetta() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "mac-os",
        component: "jre-legacy",
        version: "8u74",
        runtime: Runtime::mac("1.8.0_74", "x86_64", "legacy"),
    }])
    .await;
    // Temurin has no Java 8 JRE for Apple Silicon either (real answer: an empty list).
    mount_adoptium(&w, 8, "mac", "aarch64", b"[]".to_vec(), None).await;
    let r = req(8, Some("jre-legacy"));

    // 1. The caller asks for the Intel JVM (what lodestone-meta's needs_rosetta decides).
    let i = w
        .manager(MAC_ARM)
        .with_rosetta_installed(true)
        .ensure(&r, Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!((i.major, i.arch), (8, Arch::X86_64));
    assert!(i.java.starts_with(w.dirs.java().join("jre-legacy/mac-os")));

    // 2. Asking for a native one is satisfied by the installed Intel build (no download).
    let (sink, events) = recording_sink();
    let i = w
        .manager(MAC_ARM)
        .with_rosetta_installed(true)
        .ensure(&r, Arch::Aarch64, &sink)
        .await
        .unwrap();
    assert_eq!(i.arch, Arch::X86_64);
    assert_eq!(
        warnings(&events).len(),
        0,
        "served from disk, nothing to warn about"
    );
}

#[tokio::test]
async fn native_request_falls_back_with_a_warning_when_nothing_is_installed() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "mac-os",
        component: "jre-legacy",
        version: "8u74",
        runtime: Runtime::mac("1.8.0_74", "x86_64", "legacy"),
    }])
    .await;
    mount_adoptium(&w, 8, "mac", "aarch64", b"[]".to_vec(), None).await;
    let (sink, events) = recording_sink();
    let i = w
        .manager(MAC_ARM)
        .with_rosetta_installed(true)
        .ensure(&req(8, Some("jre-legacy")), Arch::Aarch64, &sink)
        .await
        .unwrap();
    assert_eq!(i.arch, Arch::X86_64);
    let w_texts = warnings(&events);
    assert_eq!(w_texts.len(), 1, "{w_texts:?}");
    assert!(w_texts[0].contains("No native Java 8"));
}

#[tokio::test]
async fn missing_rosetta_is_an_actionable_unsupported_error_before_any_download() {
    let w = World::new().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&w.server)
        .await;
    let err = w
        .manager(MAC_ARM)
        .with_rosetta_installed(false)
        .ensure(
            &req(8, Some("jre-legacy")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Unsupported(m) if m.contains("Rosetta")),
        "{err}"
    );
    // Native requests, and other platforms, never ask about Rosetta.
    let w2 = World::new().await;
    w2.mount_index(&[Offer {
        platform: "mac-os-arm64",
        component: "java-runtime-delta",
        version: "21",
        runtime: Runtime::mac("21.0.4", "aarch64", "m"),
    }])
    .await;
    w2.manager(MAC_ARM)
        .with_rosetta_installed(false)
        .ensure(
            &req(21, Some("java-runtime-delta")),
            Arch::Aarch64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn ensure_prefers_an_installed_runtime_and_does_not_touch_the_network() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    let m = w.manager(LINUX_X64);
    let r = req(17, Some("java-runtime-gamma"));
    let first = m
        .ensure(&r, Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap();
    let before = w.server.received_requests().await.unwrap().len();
    let second = m
        .ensure(&r, Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(w.server.received_requests().await.unwrap().len(), before);
    // A different manager (new process) finds it too, even with the server gone.
    w.server.reset().await;
    let third = w
        .manager(LINUX_X64)
        .ensure(&r, Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(first, third);
}

#[tokio::test]
async fn an_installed_runtime_that_is_too_old_is_not_reused() {
    let w = World::new().await;
    // Pretend an older Java 17 is installed under the component that now needs Java 21.
    let dest = w.dirs.java().join("java-runtime-delta/linux");
    std::fs::create_dir_all(dest.join("bin")).unwrap();
    std::fs::write(dest.join("bin/java"), fake_java_script("17.0.1", "amd64")).unwrap();
    std::fs::set_permissions(
        dest.join("bin/java"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::write(
        dest.join(lodestone_java::MARKER_FILE),
        r#"{"source":"mojang","component":"java-runtime-delta","platform":"linux","version":"old"}"#,
    )
    .unwrap();
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-delta",
        version: "new",
        runtime: Runtime::linux("21.0.4", "amd64", "v21"),
    }])
    .await;
    let i = w
        .manager(LINUX_X64)
        .ensure(
            &req(21, Some("java-runtime-delta")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert_eq!(i.major, 21);
}

#[tokio::test]
async fn user_override_wins_without_any_network() {
    let w = World::new().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&w.server)
        .await;
    let home = w.tmp.path().join("mine");
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(home.join("bin/java"), fake_java_script("11.0.2", "amd64")).unwrap();
    std::fs::set_permissions(
        home.join("bin/java"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let (sink, events) = recording_sink();
    let m = w.manager(LINUX_X64);
    let i = m
        .ensure_with(
            &req(17, Some("java-runtime-gamma")),
            Arch::X86_64,
            Some(&home.join("bin/java")),
            &sink,
        )
        .await
        .unwrap();
    assert_eq!((i.major, i.source), (11, JavaSource::User));
    assert_eq!(
        warnings(&events).len(),
        1,
        "older than required: warn, don't refuse"
    );
    // A broken override is an error, not a silent substitution.
    let err = m
        .ensure_with(
            &req(17, None),
            Arch::X86_64,
            Some(&home.join("nope")),
            &sink,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Io { .. }), "{err}");
}

#[tokio::test]
async fn mojang_comes_before_adoptium() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    let i = w
        .manager(LINUX_X64)
        .ensure(
            &req(17, Some("java-runtime-gamma")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert!(matches!(i.source, JavaSource::Mojang { .. }));
    assert_eq!(w.requests_to("/v3/").await, 0);
}

#[tokio::test]
async fn adoptium_fallback_for_linux_arm_downloads_verifies_and_unpacks() {
    let w = World::new().await;
    // Mojang has nothing for Linux ARM at all.
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-delta",
        version: "1",
        runtime: Runtime::linux("21.0.4", "amd64", "x"),
    }])
    .await;
    let rt = Runtime::linux("21.0.4", "aarch64", "temurin");
    let tarball = temurin_tarball("jdk-21.0.4+7-jre", &rt);
    let name = "OpenJDK21U-jre_aarch64_linux_hotspot_21.0.4_7.tar.gz";
    let answer = adoptium_answer(&w, name, &tarball, &sha256_hex(&tarball), "21.0.4+7-LTS");
    mount_adoptium(&w, 21, "linux", "aarch64", answer, Some((name, tarball))).await;

    let i = w
        .manager(LINUX_ARM)
        .ensure(
            &req(21, Some("java-runtime-delta")),
            Arch::Aarch64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    let root = w.dirs.java().join("temurin-21/linux-aarch64");
    assert_eq!(i.java, root.join("bin/java"));
    assert_eq!(
        (i.major, i.arch, i.source.clone()),
        (21, Arch::Aarch64, JavaSource::Adoptium)
    );
    assert_eq!(mode(&root.join("bin/java")), 0o755);
    assert_eq!(std::fs::read(root.join("lib/jvm.cfg")).unwrap(), b"temurin");
    assert!(
        !root.join("runtime.tar.gz").exists(),
        "the archive is not part of the install"
    );
    assert_no_scratch(&w);
    // Second call: served from disk.
    let dl = w.requests_to("/dl/").await;
    let again = w
        .manager(LINUX_ARM)
        .ensure(
            &req(21, Some("java-runtime-delta")),
            Arch::Aarch64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert_eq!(again, i);
    assert_eq!(w.requests_to("/dl/").await, dl);
}

#[tokio::test]
async fn adoptium_checksum_mismatch_installs_nothing() {
    let w = World::new().await;
    w.mount_index(&[]).await;
    let rt = Runtime::linux("21.0.4", "aarch64", "temurin");
    let tarball = temurin_tarball("jdk-21", &rt);
    let name = "x.tar.gz";
    let answer = adoptium_answer(
        &w,
        name,
        &tarball,
        &sha256_hex(b"something else"),
        "21.0.4+7",
    );
    mount_adoptium(&w, 21, "linux", "aarch64", answer, Some((name, tarball))).await;
    let err = w
        .manager(LINUX_ARM)
        .install_adoptium(21, Arch::Aarch64, &ProgressSink::noop())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::HashMismatch { .. }), "{err}");
    assert!(
        !w.dirs
            .java()
            .join("temurin-21")
            .join("linux-aarch64")
            .exists()
    );
    assert_no_scratch(&w);
}

#[tokio::test]
async fn versions_without_a_mojang_component_go_straight_to_adoptium() {
    let w = World::new().await;
    Mock::given(wiremock::matchers::path("/index.json"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&w.server)
        .await;
    let rt = Runtime::linux("11.0.24", "amd64", "t11");
    let tarball = temurin_tarball("jdk-11.0.24+8-jre", &rt);
    let answer = adoptium_answer(
        &w,
        "j11.tar.gz",
        &tarball,
        &sha256_hex(&tarball),
        "11.0.24+8",
    );
    mount_adoptium(
        &w,
        11,
        "linux",
        "x64",
        answer,
        Some(("j11.tar.gz", tarball)),
    )
    .await;
    let i = w
        .manager(LINUX_X64)
        .ensure(&req(11, None), Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!((i.major, i.source), (11, JavaSource::Adoptium));
}

#[tokio::test]
async fn a_missing_component_version_maps_to_mojangs_component_by_major() {
    // Versions with no javaVersion block parse to major 8 with no component: jre-legacy.
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "jre-legacy",
        version: "8u202",
        runtime: Runtime::linux("1.8.0_202", "amd64", "j8"),
    }])
    .await;
    let i = w
        .manager(LINUX_X64)
        .ensure(
            &JavaRequirement::default(),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert_eq!(
        i.source,
        JavaSource::Mojang {
            component: "jre-legacy".into()
        }
    );
    assert_eq!(i.major, 8);
}

#[tokio::test]
async fn concurrent_ensures_install_once() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    let m = w.manager(LINUX_X64);
    let r = req(17, Some("java-runtime-gamma"));
    let (s1, s2, s3) = (
        ProgressSink::noop(),
        ProgressSink::noop(),
        ProgressSink::noop(),
    );
    let m2 = m.clone();
    let (a, b, c) = tokio::join!(
        m.ensure(&r, Arch::X86_64, &s1),
        m.ensure(&r, Arch::X86_64, &s2),
        m2.ensure(&r, Arch::X86_64, &s3),
    );
    let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
    assert_eq!(a, b);
    assert_eq!(b, c);
    // Four files in the runtime, each fetched exactly once.
    assert_eq!(w.requests_to("/blob/").await, 4);
    assert_no_scratch(&w);
}

#[tokio::test]
async fn nothing_available_reports_the_first_failure() {
    let w = World::new().await;
    // Index reachable but empty; Adoptium has nothing either.
    w.mount_index(&[]).await;
    mount_adoptium(&w, 17, "linux", "x64", b"[]".to_vec(), None).await;
    let err = w
        .manager(LINUX_X64)
        .ensure(
            &req(17, Some("java-runtime-gamma")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
}

/// Install `Runtime::linux("17.0.8", .., "v1")` as java-runtime-gamma and return the world.
async fn world_with_gamma_installed() -> World {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    w.manager(LINUX_X64)
        .ensure(
            &req(17, Some("java-runtime-gamma")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    w
}

#[tokio::test]
async fn separate_managers_installing_the_same_runtime_install_it_once() {
    // Two managers have separate in-process locks, like a GUI and a CLI process: only the
    // lock file keeps them from both downloading and swapping the directory.
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    let (m1, m2, m3) = (
        w.manager(LINUX_X64),
        w.manager(LINUX_X64),
        w.manager(LINUX_X64),
    );
    let r = req(17, Some("java-runtime-gamma"));
    let sinks = [
        ProgressSink::noop(),
        ProgressSink::noop(),
        ProgressSink::noop(),
    ];
    let (a, b, c) = tokio::join!(
        m1.ensure(&r, Arch::X86_64, &sinks[0]),
        m2.ensure(&r, Arch::X86_64, &sinks[1]),
        m3.ensure(&r, Arch::X86_64, &sinks[2]),
    );
    let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
    assert_eq!(a, b);
    assert_eq!(b, c);
    assert!(matches!(a.source, JavaSource::Mojang { .. }));
    assert_eq!(w.requests_to("/blob/").await, 4, "each file fetched once");
    assert_eq!(
        w.requests_to("/v3/").await,
        0,
        "nobody fell through to Temurin"
    );
    assert_no_scratch(&w);
}

#[tokio::test]
async fn an_installed_runtime_that_fails_to_run_is_reported_not_replaced() {
    let w = world_with_gamma_installed().await;
    let root = w.dirs.java().join("java-runtime-gamma/linux");
    std::fs::write(root.join("bin/java"), "#!/bin/sh\nexit 3\n").unwrap();
    let requests = w.server.received_requests().await.unwrap().len();
    let err = w
        .manager(LINUX_X64)
        .ensure(
            &req(17, Some("java-runtime-gamma")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Process(m) if m.contains("delete that folder")),
        "{err}"
    );
    // Nothing was downloaded, deleted or replaced.
    assert_eq!(w.server.received_requests().await.unwrap().len(), requests);
    assert_eq!(
        std::fs::read(root.join("bin/java")).unwrap(),
        b"#!/bin/sh\nexit 3\n"
    );
    assert_eq!(std::fs::read(root.join("lib/jvm.cfg")).unwrap(), b"v1");
    assert_no_scratch(&w);
}

#[tokio::test]
async fn a_new_runtime_that_does_not_run_never_replaces_a_working_one() {
    let w = world_with_gamma_installed().await;
    // Mojang now offers version 2 whose java is broken.
    w.server.reset().await;
    let mut bad = Runtime::linux("17.0.9", "amd64", "v2");
    bad.files[0].1 = b"#!/bin/sh\nexit 3\n".to_vec();
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "2",
        runtime: bad,
    }])
    .await;
    let err = w
        .manager(LINUX_X64)
        .install_mojang("java-runtime-gamma", Arch::X86_64, &ProgressSink::noop())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Process(_)), "{err}");
    let root = w.dirs.java().join("java-runtime-gamma/linux");
    assert_eq!(std::fs::read(root.join("lib/jvm.cfg")).unwrap(), b"v1");
    assert_eq!(mode(&root.join("bin/java")), 0o755);
    let still = lodestone_java::probe(&root.join("bin/java")).await.unwrap();
    assert_eq!(still.version, "17.0.8");
    assert_no_scratch(&w);
}

#[tokio::test]
async fn leftover_scratch_directories_are_swept_before_installing() {
    let w = World::new().await;
    let component = w.dirs.java().join("java-runtime-gamma");
    for d in [
        ".staging-linux-dead",
        ".old-linux-dead",
        // Another platform's in-flight install must not be touched.
        ".staging-mac-os-alive",
    ] {
        std::fs::create_dir_all(component.join(d)).unwrap();
        std::fs::write(component.join(d).join("f"), "x").unwrap();
    }
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    w.manager(LINUX_X64)
        .ensure(
            &req(17, Some("java-runtime-gamma")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap();
    assert!(!component.join(".staging-linux-dead").exists());
    assert!(!component.join(".old-linux-dead").exists());
    assert!(component.join(".staging-mac-os-alive/f").exists());
}

#[tokio::test]
async fn transient_mojang_failures_do_not_fall_through_to_temurin() {
    // A 503 on the index.
    let w = World::new().await;
    Mock::given(wiremock::matchers::path("/index.json"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&w.server)
        .await;
    let err = w
        .manager(LINUX_X64)
        .ensure(
            &req(17, Some("java-runtime-gamma")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Network {
                status: Some(503),
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(w.requests_to("/v3/").await, 0);

    // A file that fails its sha1.
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "linux",
        component: "java-runtime-gamma",
        version: "1",
        runtime: Runtime::linux("17.0.8", "amd64", "v1"),
    }])
    .await;
    Mock::given(wiremock::matchers::path(format!(
        "/blob/{}",
        sha1_hex(b"v1")
    )))
    .respond_with(ResponseTemplate::new(200).set_body_bytes(b"XX".to_vec()))
    .with_priority(1)
    .mount(&w.server)
    .await;
    let err = w
        .manager(LINUX_X64)
        .ensure(
            &req(17, Some("java-runtime-gamma")),
            Arch::X86_64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::HashMismatch { .. }), "{err}");
    assert_eq!(w.requests_to("/v3/").await, 0);
}

#[tokio::test]
async fn transient_temurin_failures_do_not_fall_back_to_the_emulated_build() {
    let w = World::new().await;
    w.mount_index(&[Offer {
        platform: "mac-os",
        component: "jre-legacy",
        version: "8u74",
        runtime: Runtime::mac("1.8.0_74", "x86_64", "legacy"),
    }])
    .await;
    Mock::given(wiremock::matchers::path("/v3/assets/latest/8/hotspot"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&w.server)
        .await;
    let err = w
        .manager(MAC_ARM)
        .with_rosetta_installed(true)
        .ensure(
            &req(8, Some("jre-legacy")),
            Arch::Aarch64,
            &ProgressSink::noop(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            Error::Network {
                status: Some(502),
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(w.requests_to("/blob/").await, 0);
}
