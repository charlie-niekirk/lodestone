//! The install pipeline against a mock Mojang (wiremock): downloads, verification, natives,
//! legacy assets, idempotence, repair, `inheritsFrom` and the version cache. No real network.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use lodestone_instance::{InstanceManager, NewInstance};
use lodestone_launch::{
    LaunchDeps, MANIFEST_FILE, NATIVES_MARKER, VersionService, build_launch, install, plan_install,
};
use lodestone_net::HttpClient;
use lodestone_store::{DataDirs, MultiHasher};
use lodestone_types::{
    ErrorKind, HashAlgo, Loader, McVersion, Platform, ProgressKind, ProgressSink,
};
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn sha1(bytes: &[u8]) -> String {
    let mut h = MultiHasher::new(&[HashAlgo::Sha1]).unwrap();
    h.update(bytes);
    h.finalize().sha1.unwrap()
}

fn native_jar() -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        z.write_all(b"Manifest-Version: 1.0\n").unwrap();
        z.start_file("libnative.so", opts).unwrap();
        z.write_all(b"native-code").unwrap();
        z.finish().unwrap();
    }
    buf.into_inner()
}

const CLIENT: &[u8] = b"client-jar-bytes";
const LIBRARY: &[u8] = b"library-jar-bytes";
const LOG_CONFIG: &[u8] = b"<Configuration/>";
const ASSET_A: &[u8] = b"asset-a";
const ASSET_B: &[u8] = b"asset-bb";

/// Serves a tiny version `test-1` and returns the per-file expected request counts' mocks.
struct Upstream {
    server: MockServer,
}

impl Upstream {
    async fn start(expect: &[(&str, u64)]) -> Self {
        let server = MockServer::start().await;
        let base = server.uri();
        let native = native_jar();
        let index = json!({
            "virtual": true,
            "objects": {
                "sounds/a.ogg": {"hash": sha1(ASSET_A), "size": ASSET_A.len()},
                "lang/b.lang": {"hash": sha1(ASSET_B), "size": ASSET_B.len()},
            }
        })
        .to_string();
        let classifier = |os: &str| {
            json!({
                "path": format!("com/example/native/1.0/native-1.0-natives-{os}.jar"),
                "url": format!("{base}/lib/native.jar"),
                "sha1": sha1(&native),
                "size": native.len(),
            })
        };
        let version = json!({
            "id": "test-1",
            "type": "release",
            "mainClass": "net.minecraft.client.main.Main",
            "minecraftArguments": "--username ${auth_player_name} --gameDir ${game_directory} --assetsDir ${game_assets} --accessToken ${auth_access_token}",
            "assets": "legacy",
            "assetIndex": {"id": "legacy", "sha1": sha1(index.as_bytes()), "size": index.len(), "url": format!("{base}/index.json")},
            "downloads": {"client": {"sha1": sha1(CLIENT), "size": CLIENT.len(), "url": format!("{base}/client.jar")}},
            "javaVersion": {"component": "java-runtime-delta", "majorVersion": 21},
            "logging": {"client": {"argument": "-Dlog4j.configurationFile=${path}", "type": "log4j2-xml",
                "file": {"id": "client-test.xml", "sha1": sha1(LOG_CONFIG), "size": LOG_CONFIG.len(), "url": format!("{base}/log.xml")}}},
            "libraries": [
                {"name": "com.example:lib:1.0", "downloads": {"artifact": {
                    "path": "com/example/lib/1.0/lib-1.0.jar", "url": format!("{base}/lib/lib.jar"),
                    "sha1": sha1(LIBRARY), "size": LIBRARY.len()}}},
                {"name": "com.example:native:1.0",
                 "natives": {"osx": "natives-osx", "linux": "natives-linux", "windows": "natives-windows"},
                 "extract": {"exclude": ["META-INF/"]},
                 "downloads": {"classifiers": {
                    "natives-osx": classifier("osx"), "natives-linux": classifier("linux"),
                    "natives-windows": classifier("windows")}}}
            ]
        })
        .to_string();
        let manifest = json!({
            "latest": {"release": "test-1", "snapshot": "test-1"},
            "versions": [{"id": "test-1", "type": "release", "url": format!("{base}/v/test-1.json"),
                "sha1": sha1(version.as_bytes()), "time": "2026-01-01T00:00:00+00:00",
                "releaseTime": "2026-01-01T00:00:00+00:00", "complianceLevel": 1}]
        })
        .to_string();

        let files: Vec<(&str, Vec<u8>)> = vec![
            ("/manifest.json", manifest.into_bytes()),
            ("/v/test-1.json", version.into_bytes()),
            ("/index.json", index.into_bytes()),
            ("/client.jar", CLIENT.to_vec()),
            ("/log.xml", LOG_CONFIG.to_vec()),
            ("/lib/lib.jar", LIBRARY.to_vec()),
            ("/lib/native.jar", native),
            ("/objects/a", ASSET_A.to_vec()),
            ("/objects/b", ASSET_B.to_vec()),
        ];
        for (p, body) in files {
            let n = expect.iter().find(|(k, _)| *k == p).map_or(1, |(_, n)| *n);
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
                .expect(n)
                .named(p)
                .mount(&server)
                .await;
        }
        Self { server }
    }

    fn uri(&self) -> String {
        self.server.uri()
    }
}

struct Env {
    _tmp: tempfile::TempDir,
    dirs: DataDirs,
    deps: LaunchDeps,
    versions: VersionService,
}

fn env(upstream: &Upstream) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = DataDirs::at(tmp.path().join("data"));
    dirs.ensure().unwrap();
    let deps = LaunchDeps::new(dirs.clone(), HttpClient::new().unwrap());
    let versions = deps
        .versions()
        .with_manifest_url(format!("{}/manifest.json", upstream.uri()));
    Env {
        _tmp: tmp,
        dirs,
        deps,
        versions,
    }
}

fn recording_sink() -> (ProgressSink, Arc<Mutex<Vec<String>>>) {
    let stages = Arc::new(Mutex::new(Vec::new()));
    let s2 = stages.clone();
    let sink = ProgressSink::new(lodestone_types::JobId(1), move |e| {
        if let ProgressKind::Stage { name } = e.kind {
            s2.lock().unwrap().push(name);
        }
    });
    (sink, stages)
}

/// Point asset downloads (which always name Mojang's CDN) at the mock.
fn redirect_assets(plan: &mut lodestone_launch::InstallPlan, base: &str) {
    for d in &mut plan.assets {
        d.url = if d.url.ends_with(&sha1(ASSET_A)) {
            format!("{base}/objects/a")
        } else {
            format!("{base}/objects/b")
        };
    }
}

fn read(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[tokio::test]
async fn install_downloads_verifies_extracts_and_is_idempotent() {
    // Everything is fetched exactly once over three installs, except the library, which is
    // fetched again after it is corrupted on disk.
    let up = Upstream::start(&[("/lib/lib.jar", 2)]).await;
    let env = env(&up);
    let instance = InstanceManager::new(env.dirs.clone())
        .create(NewInstance {
            name: "Test".into(),
            group: None,
            game_version: McVersion::new("test-1"),
            loader: Loader::Vanilla,
            loader_version: None,
            icon: None,
        })
        .await
        .unwrap();

    let plan_for = || async {
        let mut plan = plan_install(&env.versions, "test-1", &instance, Platform::current())
            .await
            .unwrap();
        assert!(
            plan.assets
                .iter()
                .all(|d| d.url.starts_with(lodestone_meta::RESOURCES_URL))
        );
        redirect_assets(&mut plan, &up.uri());
        // The override must match the plan's arch, or install falls back to a managed
        // runtime (from the network).
        let arch = match plan.platform.arch {
            lodestone_types::Arch::Aarch64 => "aarch64",
            _ => "x86_64",
        };
        plan.java_override = Some(common::fake_java(
            &env._tmp.path().join(format!("jdk-{arch}")),
            arch,
        ));
        plan
    };

    let plan = plan_for().await;
    let (sink, stages) = recording_sink();
    let installed = install(&plan, &env.deps, &sink).await.unwrap();
    assert_eq!(
        *stages.lock().unwrap(),
        vec![
            "Downloading game files",
            "Downloading assets",
            "Preparing legacy assets",
            "Extracting natives",
            "Preparing Java",
        ]
    );

    let d = &env.dirs;
    assert_eq!(read(&d.versions().join("test-1/test-1.jar")), CLIENT);
    assert!(!read(&d.versions().join(MANIFEST_FILE)).is_empty());
    let lib = d.libraries().join("com/example/lib/1.0/lib-1.0.jar");
    assert_eq!(read(&lib), LIBRARY);
    assert_eq!(
        read(&d.assets().join("log_configs/client-test.xml")),
        LOG_CONFIG
    );
    assert!(!read(&d.assets().join("indexes/legacy.json")).is_empty());
    let obj = |b: &[u8]| {
        let h = sha1(b);
        d.assets().join("objects").join(&h[..2]).join(h)
    };
    assert_eq!(read(&obj(ASSET_A)), ASSET_A);
    assert_eq!(read(&obj(ASSET_B)), ASSET_B);
    // Legacy `virtual` index: copied under its names.
    let virt = d.assets().join("virtual/legacy");
    assert_eq!(read(&virt.join("sounds/a.ogg")), ASSET_A);
    assert_eq!(read(&virt.join("lang/b.lang")), ASSET_B);
    assert_eq!(installed.game_assets, virt);
    // Natives extracted without META-INF.
    let natives = instance.dir.join("natives");
    assert_eq!(read(&natives.join("libnative.so")), b"native-code");
    assert!(!natives.join("META-INF").exists());
    assert!(natives.join(NATIVES_MARKER).is_file());
    // Classpath: library, then the client jar last. The native jar is not on it.
    assert_eq!(
        installed.classpath,
        vec![lib.clone(), d.versions().join("test-1/test-1.jar")]
    );
    let java = plan.java_override.clone().unwrap();
    assert_eq!(installed.java.java, java);
    assert!(instance.minecraft_dir().is_dir());

    // The command line uses what was installed.
    let launch = build_launch(
        &installed,
        &instance,
        &common::settings(&[]),
        &common::identity(),
    )
    .unwrap();
    assert_eq!(launch.program, java);
    assert!(launch.args.contains(&virt.to_string_lossy().into_owned()));
    assert!(launch.args.contains(&format!(
        "-Dlog4j.configurationFile={}",
        d.assets().join("log_configs/client-test.xml").display()
    )));

    // Second run: nothing is downloaded again (wiremock checks the counts on drop), natives
    // are left alone.
    let marker_before = std::fs::metadata(natives.join(NATIVES_MARKER))
        .unwrap()
        .modified()
        .unwrap();
    let plan = plan_for().await;
    install(&plan, &env.deps, &ProgressSink::noop())
        .await
        .unwrap();
    let marker_after = std::fs::metadata(natives.join(NATIVES_MARKER))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(marker_before, marker_after);

    // A corrupted library (same size, wrong content) is detected by hash and replaced.
    std::fs::write(&lib, b"LIBRARY-JAR-BYTES").unwrap();
    install(&plan, &env.deps, &ProgressSink::noop())
        .await
        .unwrap();
    assert_eq!(read(&lib), LIBRARY);
    // No temp files left behind in shared directories.
    let leftovers: Vec<_> = walk(&d.root)
        .into_iter()
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.contains(".part-") || n.contains("-staging-") || n.contains("-old-")
        })
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test]
async fn a_java_override_of_the_wrong_arch_is_not_used() {
    // An arm64 JDK as the override for a version that runs as x86_64 under Rosetta: install
    // must not launch it. Here it falls back to the managed x86_64 runtime, which (with
    // Rosetta reported missing) fails before any download — never an arch mismatch.
    let up = Upstream::start(&[]).await;
    let mut env = env(&up);
    let arm_java = common::fake_java(&env._tmp.path().join("arm-jdk"), "aarch64");
    let apple_silicon = Platform {
        os: lodestone_types::Os::MacOs,
        arch: lodestone_types::Arch::Aarch64,
    };
    env.deps.java = lodestone_java::RuntimeManager::new(
        env.dirs.clone(),
        HttpClient::new().unwrap(),
        env.deps.downloads.clone(),
    )
    .with_host(apple_silicon)
    .with_rosetta_installed(false);
    let instance = InstanceManager::new(env.dirs.clone())
        .create(NewInstance {
            name: "Test".into(),
            group: None,
            game_version: McVersion::new("test-1"),
            loader: Loader::Vanilla,
            loader_version: None,
            icon: None,
        })
        .await
        .unwrap();
    let mut plan = plan_install(&env.versions, "test-1", &instance, Platform::current())
        .await
        .unwrap();
    redirect_assets(&mut plan, &up.uri());
    plan.platform = Platform {
        os: lodestone_types::Os::MacOs,
        arch: lodestone_types::Arch::X86_64,
    };
    plan.java_override = Some(arm_java);

    let warnings = Arc::new(Mutex::new(Vec::new()));
    let w2 = warnings.clone();
    let sink = ProgressSink::new(lodestone_types::JobId(1), move |e| {
        if let ProgressKind::Warning { text } = e.kind {
            w2.lock().unwrap().push(text);
        }
    });
    let err = install(&plan, &env.deps, &sink).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported, "{err}");
    assert!(err.to_string().contains("Rosetta"), "{err}");
    let warnings = warnings.lock().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("built for Aarch64") && w.contains("own X86_64 Java")),
        "{warnings:?}"
    );
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        out.push(p.clone());
        if p.is_dir() {
            out.extend(walk(&p));
        }
    }
    out
}

#[tokio::test]
async fn resolve_merges_local_loader_profile_over_cached_parent() {
    let up = Upstream::start(&[
        ("/index.json", 0),
        ("/client.jar", 0),
        ("/log.xml", 0),
        ("/lib/lib.jar", 0),
        ("/lib/native.jar", 0),
        ("/objects/a", 0),
        ("/objects/b", 0),
    ])
    .await;
    let env = env(&up);
    let child = env.dirs.versions().join("child-1/child-1.json");
    std::fs::create_dir_all(child.parent().unwrap()).unwrap();
    std::fs::write(
        &child,
        json!({
            "id": "child-1", "inheritsFrom": "test-1", "mainClass": "com.example.Loader",
            "libraries": [{"name": "com.example:extra:2.0", "url": "https://maven.example.com/"}]
        })
        .to_string(),
    )
    .unwrap();
    let v = env.versions.resolve("child-1").await.unwrap();
    assert_eq!(v.id.as_str(), "child-1");
    assert_eq!(v.main_class.as_deref(), Some("com.example.Loader"));
    assert_eq!(v.client_jar_id(), "test-1");
    assert_eq!(v.libraries.len(), 3);
    assert_eq!(v.libraries[0].name, "com.example:extra:2.0");
    assert!(v.minecraft_arguments.is_some(), "parent's arguments kept");
    // The parent is now cached and verified; resolving again needs no network.
    drop(up);
    let again = env.versions.resolve("child-1").await.unwrap();
    assert_eq!(again, v);
}

#[tokio::test]
async fn resolve_rejects_tampered_json_and_unknown_ids() {
    let server = MockServer::start().await;
    let base = server.uri();
    let manifest = json!({
        "latest": {"release": "bad", "snapshot": "bad"},
        "versions": [{"id": "bad", "type": "release", "url": format!("{base}/v/bad.json"),
            "sha1": sha1(b"what the manifest promised"), "time": "2026-01-01T00:00:00+00:00",
            "releaseTime": "2026-01-01T00:00:00+00:00"}]
    });
    Mock::given(path("/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
        .mount(&server)
        .await;
    Mock::given(path("/v/bad.json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"id":"bad"}"#))
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dirs = DataDirs::at(tmp.path());
    dirs.ensure().unwrap();
    let versions = LaunchDeps::new(dirs.clone(), HttpClient::new().unwrap())
        .versions()
        .with_manifest_url(format!("{base}/manifest.json"));

    let err = versions.resolve("bad").await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::HashMismatch, "{err}");
    assert!(!dirs.versions().join("bad/bad.json").exists());

    let err = versions.resolve("nope").await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound, "{err}");
    let err = versions.resolve("../escape").await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unsupported, "{err}");
}

#[tokio::test]
async fn manifest_is_cached_and_survives_an_outage() {
    let server = MockServer::start().await;
    let manifest = json!({"latest": {"release": "a", "snapshot": "a"}, "versions": []});
    Mock::given(path("/manifest.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
        .up_to_n_times(2)
        .expect(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/manifest.json"))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(2)
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let dirs = DataDirs::at(tmp.path());
    dirs.ensure().unwrap();
    let versions = LaunchDeps::new(dirs.clone(), HttpClient::new().unwrap())
        .versions()
        .with_manifest_url(format!("{}/manifest.json", server.uri()));

    let hour = Duration::from_secs(3600);
    versions.manifest(hour).await.unwrap(); // fetch #1
    versions.manifest(hour).await.unwrap(); // cached
    versions.manifest(Duration::ZERO).await.unwrap(); // fetch #2
    // Server now fails: the stale copy is used.
    let m = versions.manifest(Duration::ZERO).await.unwrap();
    assert_eq!(m.latest.release.as_str(), "a");
    // Without a cache the failure is reported.
    std::fs::remove_file(dirs.versions().join(MANIFEST_FILE)).unwrap();
    assert!(versions.manifest(Duration::ZERO).await.is_err());
}
