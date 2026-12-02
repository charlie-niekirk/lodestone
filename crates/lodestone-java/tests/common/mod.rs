#![allow(dead_code, clippy::unwrap_used)]
//! Shared fixtures: a fake Mojang/Adoptium world served by wiremock, with "java" binaries that
//! are shell scripts answering `-XshowSettings:properties -version`.

use lodestone_java::{Endpoints, RuntimeManager};
use lodestone_net::{DownloadLimits, DownloadManager, HttpClient};
use lodestone_store::{DataDirs, MultiHasher};
use lodestone_types::{
    Arch, HashAlgo, JobId, Os, Platform, ProgressEvent, ProgressKind, ProgressSink,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const MAC_ARM: Platform = Platform {
    os: Os::MacOs,
    arch: Arch::Aarch64,
};
pub const LINUX_X64: Platform = Platform {
    os: Os::Linux,
    arch: Arch::X86_64,
};
pub const LINUX_ARM: Platform = Platform {
    os: Os::Linux,
    arch: Arch::Aarch64,
};

pub fn sha1_hex(bytes: &[u8]) -> String {
    let mut h = MultiHasher::new(&[HashAlgo::Sha1]).unwrap();
    h.update(bytes);
    h.finalize().sha1.unwrap()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = MultiHasher::new(&[HashAlgo::Sha256]).unwrap();
    h.update(bytes);
    h.finalize().sha256.unwrap()
}

/// A shell script that prints the `-XshowSettings` output of a JVM living two directories up
/// from the script (`<home>/bin/java`).
pub fn fake_java_script(version: &str, os_arch: &str) -> Vec<u8> {
    format!(
        "#!/bin/sh\nhome=$(cd \"$(dirname \"$0\")/..\" && pwd)\ncat >&2 <<EOF\nProperty settings:\n    java.home = $home\n    java.vendor = Fake\n    java.version = {version}\n    os.arch = {os_arch}\nEOF\n"
    )
    .into_bytes()
}

/// What a runtime directory should contain.
#[derive(Clone, Default)]
pub struct Runtime {
    /// `(path, body, executable)`
    pub files: Vec<(String, Vec<u8>, bool)>,
    pub dirs: Vec<String>,
    /// `(path, target)`
    pub links: Vec<(String, String)>,
}

impl Runtime {
    /// Linux-style layout. `marker` ends up in `lib/jvm.cfg` so versions differ in content.
    pub fn linux(version: &str, os_arch: &str, marker: &str) -> Self {
        Self {
            files: vec![
                ("bin/java".into(), fake_java_script(version, os_arch), true),
                ("lib/jvm.cfg".into(), marker.as_bytes().to_vec(), false),
                ("lib/libjvm.so".into(), vec![0x7f, b'E', b'L', b'F'], false),
                ("bin/keytool".into(), b"#!/bin/sh\n".to_vec(), true),
            ],
            dirs: vec!["bin".into(), "lib".into(), "conf".into(), "legal".into()],
            links: vec![("legal/LICENSE".into(), "../lib/jvm.cfg".into())],
        }
    }

    /// macOS-style layout (`jre.bundle/Contents/Home`).
    pub fn mac(version: &str, os_arch: &str, marker: &str) -> Self {
        let home = "jre.bundle/Contents/Home";
        Self {
            files: vec![
                (
                    format!("{home}/bin/java"),
                    fake_java_script(version, os_arch),
                    true,
                ),
                (
                    format!("{home}/lib/jvm.cfg"),
                    marker.as_bytes().to_vec(),
                    false,
                ),
            ],
            dirs: vec![
                "jre.bundle".into(),
                "jre.bundle/Contents".into(),
                home.to_string(),
                format!("{home}/bin"),
                format!("{home}/lib"),
            ],
            links: vec![("jre.bundle/Contents/MacOS".into(), "Home/bin".into())],
        }
    }
}

/// One platform/component entry of the fake index.
pub struct Offer {
    pub platform: &'static str,
    pub component: &'static str,
    pub version: &'static str,
    pub runtime: Runtime,
}

pub struct World {
    pub server: MockServer,
    pub tmp: tempfile::TempDir,
    pub dirs: DataDirs,
}

impl World {
    pub async fn new() -> Self {
        let server = MockServer::start().await;
        let tmp = tempfile::tempdir().unwrap();
        let dirs = DataDirs::at(tmp.path().join("data"));
        Self { server, tmp, dirs }
    }

    pub fn url(&self, route: &str) -> String {
        format!("{}{route}", self.server.uri())
    }

    pub fn manager(&self, host: Platform) -> RuntimeManager {
        let http = HttpClient::new().unwrap();
        let downloads = DownloadManager::new(
            http.clone(),
            DownloadLimits {
                retries: 0,
                backoff_base: Duration::from_millis(1),
                ..DownloadLimits::default()
            },
        );
        RuntimeManager::new(self.dirs.clone(), http, downloads)
            .with_host(host)
            .with_endpoints(Endpoints {
                mojang_index: self.url("/index.json"),
                adoptium_api: self.server.uri(),
            })
    }

    async fn serve(&self, route: &str, body: Vec<u8>) {
        Mock::given(method("GET"))
            .and(path(route.to_owned()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&self.server)
            .await;
    }

    /// Serve an index offering `offers`; platforms/components not listed get empty arrays or
    /// are absent, like the real one.
    pub async fn mount_index(&self, offers: &[Offer]) {
        let mut platforms: BTreeMap<&str, BTreeMap<&str, Vec<Value>>> = BTreeMap::new();
        for (i, o) in offers.iter().enumerate() {
            let (manifest, blobs) = manifest_for(&o.runtime, &self.server.uri());
            for (hash, body) in blobs {
                self.serve(&format!("/blob/{hash}"), body).await;
            }
            let route = format!("/manifest/{i}.json");
            self.serve(&route, manifest.clone()).await;
            platforms.entry(o.platform).or_default().entry(o.component).or_default().push(json!({
                "availability": {"group": 1, "progress": 100},
                "manifest": {"sha1": sha1_hex(&manifest), "size": manifest.len(), "url": self.url(&route)},
                "version": {"name": o.version, "released": "2026-01-01T00:00:00+00:00"},
            }));
        }
        let body = serde_json::to_vec(&platforms).unwrap();
        self.serve("/index.json", body).await;
    }

    pub async fn requests_to(&self, prefix: &str) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path().starts_with(prefix))
            .count()
    }
}

/// Manifest JSON for a runtime plus the blobs `(sha1, bytes)` it references.
pub fn manifest_for(rt: &Runtime, base: &str) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let mut files = serde_json::Map::new();
    let mut blobs = Vec::new();
    for d in &rt.dirs {
        files.insert(d.clone(), json!({"type": "directory"}));
    }
    for (p, body, exec) in &rt.files {
        let sha = sha1_hex(body);
        files.insert(
            p.clone(),
            json!({
                "type": "file",
                "executable": exec,
                "downloads": {
                    "raw": {"sha1": sha, "size": body.len(), "url": format!("{base}/blob/{sha}")},
                    "lzma": {"sha1": "00", "size": 1, "url": format!("{base}/lzma-is-never-fetched")},
                },
            }),
        );
        blobs.push((sha, body.clone()));
    }
    for (p, target) in &rt.links {
        files.insert(p.clone(), json!({"type": "link", "target": target}));
    }
    (serde_json::to_vec(&json!({"files": files})).unwrap(), blobs)
}

pub fn recording_sink() -> (ProgressSink, Arc<Mutex<Vec<ProgressEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let e2 = events.clone();
    (
        ProgressSink::new(JobId(1), move |e| e2.lock().unwrap().push(e)),
        events,
    )
}

pub fn warnings(events: &Mutex<Vec<ProgressEvent>>) -> Vec<String> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match &e.kind {
            ProgressKind::Warning { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// A `.tar.gz` like Temurin's: one top-level directory containing the runtime.
pub fn temurin_tarball(top: &str, rt: &Runtime) -> Vec<u8> {
    let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut b = tar::Builder::new(enc);
    for (p, body, exec) in &rt.files {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(if *exec { 0o755 } else { 0o644 });
        h.set_entry_type(tar::EntryType::Regular);
        b.append_data(&mut h, format!("{top}/{p}"), body.as_slice())
            .unwrap();
    }
    b.into_inner().unwrap().finish().unwrap()
}

/// An Adoptium `assets/latest` answer pointing at `/dl/<name>` on the mock server.
pub fn adoptium_answer(
    world: &World,
    name: &str,
    tarball: &[u8],
    sha256: &str,
    version: &str,
) -> Vec<u8> {
    serde_json::to_vec(&json!([{
        "binary": {
            "architecture": "x64", "image_type": "jre", "os": "linux", "project": "jdk",
            "package": {
                "checksum": sha256,
                "link": world.url(&format!("/dl/{name}")),
                "name": name,
                "size": tarball.len(),
            },
        },
        "release_name": "jdk",
        "vendor": "eclipse",
        "version": {"openjdk_version": version, "major": 21},
    }]))
    .unwrap()
}

pub async fn mount_adoptium(
    world: &World,
    major: u32,
    os: &str,
    arch: &str,
    answer: Vec<u8>,
    tarball: Option<(&str, Vec<u8>)>,
) {
    Mock::given(method("GET"))
        .and(path(format!("/v3/assets/latest/{major}/hotspot")))
        .and(wiremock::matchers::query_param("architecture", arch))
        .and(wiremock::matchers::query_param("os", os))
        .and(wiremock::matchers::query_param("image_type", "jre"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(answer))
        .mount(&world.server)
        .await;
    if let Some((name, bytes)) = tarball {
        world.serve(&format!("/dl/{name}"), bytes).await;
    }
}
