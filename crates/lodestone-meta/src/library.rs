//! Libraries: Maven coordinates, rules, the two natives shapes, and classpath resolution.
//!
//! Natives come in two shapes and both are supported:
//!
//! * **Legacy** (LWJGL 2 and early LWJGL 3, up to 1.18): a `natives` map from OS name to a
//!   classifier (`natives-windows-${arch}`), with the jar under `downloads.classifiers`. These
//!   jars are extracted into the natives directory (honouring `extract.exclude`), never put on
//!   the classpath.
//! * **Modern** (1.19+): each native jar is its own library whose coordinate carries the
//!   classifier (`org.lwjgl:lwjgl:3.3.1:natives-macos-arm64`), gated by `rules`. These go on
//!   the classpath and LWJGL extracts them itself.

use std::collections::{BTreeMap, HashSet};

use lodestone_types::{Arch, Error, Os, Platform, Result};
use serde::{Deserialize, Serialize};

use crate::rules::{Rule, RuleContext, rules_allow};
use crate::version::VersionJson;

/// One entry of a version JSON's `libraries`. Covers Mojang (`downloads`), Fabric/Quilt
/// (`url` + top-level hashes) and legacy Forge (`url`, `clientreq`, `checksums`) shapes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Library {
    /// Maven coordinate `group:artifact:version[:classifier][@ext]`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<LibraryDownloads>,
    /// Maven repository base for libraries without `downloads` (Fabric, Quilt, old Forge).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    /// Legacy natives: OS name → classifier, which may contain `${arch}` (`32`/`64`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub natives: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<ExtractRules>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Legacy Forge: `false` means server-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clientreq: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serverreq: Option<bool>,
    /// Legacy Forge: accepted SHA-1s.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checksums: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryDownloads {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<DownloadArtifact>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub classifiers: BTreeMap<String, DownloadArtifact>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadArtifact {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Empty for jars an installer produces locally (Forge); treated as "no URL".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractRules {
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// A file to fetch into `libraries/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryArtifact {
    /// Relative to the `libraries/` directory, `/`-separated.
    pub path: String,
    /// `None` when the jar has no download (produced by a loader installer).
    pub url: Option<String>,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    /// Maven coordinate, including the natives classifier for native jars.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
}

/// A legacy native jar to extract into the natives directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeArtifact {
    pub artifact: LibraryArtifact,
    /// Path prefixes to skip when extracting (usually `META-INF/`).
    pub extract_exclude: Vec<String>,
}

/// Libraries that apply to one platform, in version-JSON order, de-duplicated by path.
/// The client jar itself is **not** included; see [`VersionJson::client_jar_id`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedLibraries {
    pub classpath: Vec<LibraryArtifact>,
    pub natives: Vec<NativeArtifact>,
}

/// Parsed Maven coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Coordinate<'a> {
    pub group: &'a str,
    pub artifact: &'a str,
    pub version: &'a str,
    pub classifier: Option<&'a str>,
    pub ext: &'a str,
}

impl<'a> Coordinate<'a> {
    pub(crate) fn parse(coords: &'a str) -> Result<Self> {
        let bad = || Error::parse("Maven coordinate", format!("`{coords}`"));
        let (main, ext) = match coords.rsplit_once('@') {
            Some((main, ext)) => (main, ext),
            None => (coords, "jar"),
        };
        let parts: Vec<&str> = main.split(':').collect();
        let (group, artifact, version, classifier) = match parts.as_slice() {
            [g, a, v] => (*g, *a, *v, None),
            [g, a, v, c] => (*g, *a, *v, Some(*c)),
            _ => return Err(bad()),
        };
        if [group, artifact, version, ext].iter().any(|s| s.is_empty())
            || classifier.is_some_and(str::is_empty)
        {
            return Err(bad());
        }
        Ok(Self {
            group,
            artifact,
            version,
            classifier,
            ext,
        })
    }

    pub(crate) fn path(&self) -> String {
        let classifier = self.classifier.map(|c| format!("-{c}")).unwrap_or_default();
        format!(
            "{group}/{a}/{v}/{a}-{v}{classifier}.{ext}",
            group = self.group.replace('.', "/"),
            a = self.artifact,
            v = self.version,
            ext = self.ext,
        )
    }
}

/// `group:artifact:version[:classifier][@ext]` →
/// `group/path/artifact/version/artifact-version[-classifier].ext` (extension defaults to `jar`).
pub fn maven_path(coords: &str) -> Result<String> {
    Coordinate::parse(coords).map(|c| c.path())
}

impl Library {
    /// The identity used when a child profile overrides a parent's library:
    /// `group:artifact[:classifier]`, plus `:natives` for entries with a legacy `natives` map,
    /// so a child that only replaces the plain jar does not silently drop the parent's natives.
    /// Falls back to the raw name if it is not a valid coordinate.
    pub fn dedupe_key(&self) -> String {
        let key = self.artifact_key();
        if self.natives.is_empty() {
            key
        } else {
            format!("{key}:natives")
        }
    }

    /// `group:artifact[:classifier]`, ignoring any `natives` map.
    pub(crate) fn artifact_key(&self) -> String {
        match Coordinate::parse(&self.name) {
            Ok(c) => match c.classifier {
                Some(cl) => format!("{}:{}:{cl}", c.group, c.artifact),
                None => format!("{}:{}", c.group, c.artifact),
            },
            Err(_) => self.name.clone(),
        }
    }

    /// Whether this library is used by the client in `ctx`.
    pub fn applies(&self, ctx: &RuleContext) -> bool {
        self.clientreq != Some(false) && rules_allow(&self.rules, ctx)
    }

    /// The jar this library puts on the classpath, if any.
    ///
    /// With `downloads`, that is `downloads.artifact`. Without, the path comes from the
    /// coordinate and the URL from `url` (or [`LIBRARIES_URL`](crate::LIBRARIES_URL)), except
    /// for legacy natives-only entries, which have no classpath jar.
    pub fn classpath_artifact(&self) -> Option<LibraryArtifact> {
        match &self.downloads {
            Some(d) => {
                let a = d.artifact.as_ref()?;
                self.artifact_from_download(a, &self.name)
            }
            None if !self.natives.is_empty() => None,
            None => self.artifact_from_maven(&self.name, true),
        }
    }

    /// The legacy native classifier for `platform`, with `${arch}` substituted.
    pub fn native_classifier(&self, platform: Platform) -> Option<String> {
        if self.natives.is_empty() {
            return None;
        }
        let os = platform.os.mojang_name();
        let arch_key = match platform.arch {
            Arch::Aarch64 => Some(format!("{os}-arm64")),
            _ => None,
        };
        let classifier = arch_key
            .and_then(|k| self.natives.get(&k))
            .or_else(|| self.natives.get(os))?;
        let bits = if platform.arch.is_64_bit() {
            "64"
        } else {
            "32"
        };
        Some(classifier.replace("${arch}", bits))
    }

    /// The legacy native jar to extract on `platform`, if this library has one.
    pub fn native_artifact(&self, platform: Platform) -> Option<NativeArtifact> {
        let classifier = self.native_classifier(platform)?;
        let name = with_classifier(&self.name, &classifier);
        let artifact = match &self.downloads {
            Some(d) => match d.classifiers.get(&classifier) {
                Some(a) => self.artifact_from_download(a, &name)?,
                None => {
                    tracing::warn!(library = %self.name, %classifier, "native classifier missing from downloads; skipping");
                    return None;
                }
            },
            // The top-level hashes describe the main jar, not the classifier jar.
            None => self.artifact_from_maven(&name, false)?,
        };
        Some(NativeArtifact {
            artifact,
            extract_exclude: self
                .extract
                .as_ref()
                .map(|e| e.exclude.clone())
                .unwrap_or_default(),
        })
    }

    fn artifact_from_download(&self, a: &DownloadArtifact, name: &str) -> Option<LibraryArtifact> {
        let path = match &a.path {
            Some(p) if !p.is_empty() => p.clone(),
            _ => match maven_path(name) {
                Ok(p) => p,
                Err(err) => {
                    tracing::warn!(library = %name, %err, "library has no path and an invalid coordinate; skipping");
                    return None;
                }
            },
        };
        Some(LibraryArtifact {
            path,
            url: a.url.clone().filter(|u| !u.is_empty()),
            sha1: a.sha1.clone(),
            size: a.size,
            name: name.to_owned(),
            sha256: None,
            sha512: None,
        })
    }

    /// `with_hashes`: whether the library's top-level `sha1`/`size`/... describe this file
    /// (true for the main jar, false for a natives classifier jar).
    fn artifact_from_maven(&self, name: &str, with_hashes: bool) -> Option<LibraryArtifact> {
        let path = match maven_path(name) {
            Ok(p) => p,
            Err(err) => {
                tracing::warn!(library = %name, %err, "invalid library coordinate; skipping");
                return None;
            }
        };
        let base = self
            .url
            .as_deref()
            .filter(|u| !u.is_empty())
            .unwrap_or(crate::LIBRARIES_URL);
        let url = format!("{}/{}", base.trim_end_matches('/'), path);
        if !with_hashes {
            return Some(LibraryArtifact {
                path,
                url: Some(url),
                sha1: None,
                size: None,
                name: name.to_owned(),
                sha256: None,
                sha512: None,
            });
        }
        Some(LibraryArtifact {
            path,
            url: Some(url),
            sha1: self
                .sha1
                .clone()
                .or_else(|| self.checksums.first().cloned()),
            size: self.size,
            name: name.to_owned(),
            sha256: self.sha256.clone(),
            sha512: self.sha512.clone(),
        })
    }
}

/// Inserts a classifier into a coordinate, keeping any `@ext`.
fn with_classifier(name: &str, classifier: &str) -> String {
    match name.rsplit_once('@') {
        Some((main, ext)) => format!("{main}:{classifier}@{ext}"),
        None => format!("{name}:{classifier}"),
    }
}

/// Resolves the classpath and legacy natives for `ctx`, in version-JSON order.
///
/// Entries are de-duplicated by `path` only: a version JSON may list the same coordinate twice
/// (once for the classpath jar, once for its natives) and both roles must survive.
pub fn resolve_libraries(v: &VersionJson, ctx: &RuleContext) -> ResolvedLibraries {
    let mut out = ResolvedLibraries::default();
    let mut seen_cp = HashSet::new();
    let mut seen_native = HashSet::new();
    for lib in v.libraries.iter().filter(|l| l.applies(ctx)) {
        if let Some(a) = lib.classpath_artifact()
            && seen_cp.insert(a.path.clone())
        {
            out.classpath.push(a);
        }
        if let Some(n) = lib.native_artifact(ctx.platform)
            && seen_native.insert(n.artifact.path.clone())
        {
            out.natives.push(n);
        }
    }
    out
}

/// True on Apple Silicon when this version's natives have no arm64 build (LWJGL 2 / early
/// LWJGL 3), so the game must run on an x86_64 JVM under Rosetta, with
/// `platform.arch = X86_64` for rule evaluation.
///
/// Data-driven: looks at the natives that apply on `osx` (both shapes) and asks whether any is
/// an arm64 build. A version with no macOS natives at all does not need Rosetta.
pub fn needs_rosetta(v: &VersionJson, host: Platform) -> bool {
    if host.os != Os::MacOs || host.arch != Arch::Aarch64 {
        return false;
    }
    let ctx = RuleContext::new(host);
    let mut any_native = false;
    let mut any_arm64 = false;
    for lib in v.libraries.iter().filter(|l| l.applies(&ctx)) {
        if let Some(classifier) = lib.native_classifier(host) {
            any_native = true;
            any_arm64 |= is_arm64_classifier(&classifier);
        }
        if let Ok(c) = Coordinate::parse(&lib.name)
            && let Some(classifier) = c.classifier
            && classifier.starts_with("natives-")
        {
            any_native = true;
            any_arm64 |= is_arm64_classifier(classifier);
        }
    }
    any_native && !any_arm64
}

/// The platform the game should run as on `host`: `x86_64` (under Rosetta) when
/// [`needs_rosetta`] says so, otherwise `host`. Use it for [`RuleContext::platform`] and to
/// pick the Java runtime's architecture.
pub fn effective_platform(v: &VersionJson, host: Platform) -> Platform {
    if needs_rosetta(v, host) {
        Platform {
            os: host.os,
            arch: Arch::X86_64,
        }
    } else {
        host
    }
}

fn is_arm64_classifier(classifier: &str) -> bool {
    classifier.contains("arm64")
        || classifier.contains("aarch64")
        || classifier.contains("aarch_64")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lib(v: serde_json::Value) -> Library {
        serde_json::from_value(v).unwrap()
    }

    const LINUX64: Platform = Platform {
        os: Os::Linux,
        arch: Arch::X86_64,
    };

    #[test]
    fn maven_paths() {
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.3.1").unwrap(),
            "org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1.jar"
        );
        assert_eq!(
            maven_path("org.lwjgl:lwjgl:3.3.1:natives-macos-arm64").unwrap(),
            "org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1-natives-macos-arm64.jar"
        );
        assert_eq!(
            maven_path("de.oceanlabs.mcp:mcp_config:1.20.1-20230612.114412@zip").unwrap(),
            "de/oceanlabs/mcp/mcp_config/1.20.1-20230612.114412/mcp_config-1.20.1-20230612.114412.zip"
        );
        assert_eq!(
            maven_path("net.neoforged:neoforge:21.1.1:client@txt").unwrap(),
            "net/neoforged/neoforge/21.1.1/neoforge-21.1.1-client.txt"
        );
        assert_eq!(
            maven_path("io.netty:netty-transport-native-epoll:4.1.82.Final:linux-aarch_64")
                .unwrap(),
            "io/netty/netty-transport-native-epoll/4.1.82.Final/netty-transport-native-epoll-4.1.82.Final-linux-aarch_64.jar"
        );
        for bad in ["", "a:b", "a:b:c:d:e", "a::c", "a:b:c@", "a:b:c:"] {
            assert!(maven_path(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn dedupe_keys() {
        let k = |n: &str| lib(json!({ "name": n })).dedupe_key();
        assert_eq!(k("org.ow2.asm:asm:9.5"), "org.ow2.asm:asm");
        assert_eq!(
            k("org.lwjgl:lwjgl:3.3.1:natives-linux"),
            "org.lwjgl:lwjgl:natives-linux"
        );
        assert_eq!(k("x:y:1@zip"), "x:y");
        let natives = lib(
            json!({ "name": "org.lwjgl:lwjgl:3.2.2", "natives": { "linux": "natives-linux" } }),
        );
        assert_eq!(natives.dedupe_key(), "org.lwjgl:lwjgl:natives");
        assert_eq!(k("not a coordinate"), "not a coordinate");
    }

    #[test]
    fn fabric_style_library_uses_repo_url() {
        let l = lib(json!({
            "name": "net.fabricmc:fabric-loader:0.16.14",
            "url": "https://maven.fabricmc.net/",
            "sha1": "abc", "size": 10
        }));
        let a = l.classpath_artifact().unwrap();
        assert_eq!(
            a.url.as_deref(),
            Some(
                "https://maven.fabricmc.net/net/fabricmc/fabric-loader/0.16.14/fabric-loader-0.16.14.jar"
            )
        );
        assert_eq!(a.sha1.as_deref(), Some("abc"));
        assert_eq!(a.size, Some(10));
    }

    #[test]
    fn bare_library_defaults_to_mojang_repo() {
        let a = lib(json!({ "name": "net.minecraft:launchwrapper:1.12" }))
            .classpath_artifact()
            .unwrap();
        assert_eq!(
            a.url.as_deref(),
            Some(
                "https://libraries.minecraft.net/net/minecraft/launchwrapper/1.12/launchwrapper-1.12.jar"
            )
        );
    }

    #[test]
    fn forge_empty_url_means_local() {
        let l = lib(json!({
            "name": "net.minecraftforge:forge:1.20.1-47.2.0:client",
            "downloads": { "artifact": { "path": "net/minecraftforge/forge/1.20.1-47.2.0/forge-1.20.1-47.2.0-client.jar", "url": "", "sha1": "x", "size": 1 } }
        }));
        assert_eq!(l.classpath_artifact().unwrap().url, None);
    }

    #[test]
    fn legacy_server_only_library_is_skipped() {
        let l = lib(json!({ "name": "a:b:1", "clientreq": false, "serverreq": true }));
        assert!(!l.applies(&RuleContext::new(LINUX64)));
    }

    #[test]
    fn natives_arch_substitution() {
        let l = lib(json!({
            "name": "tv.twitch:twitch-external-platform:4.5",
            "natives": { "windows": "natives-windows-${arch}" },
            "extract": { "exclude": ["META-INF/"] },
            "downloads": { "classifiers": {
                "natives-windows-32": { "path": "p32.jar", "url": "u32", "sha1": "s", "size": 1 },
                "natives-windows-64": { "path": "p64.jar", "url": "u64", "sha1": "s", "size": 1 }
            } }
        }));
        let win64 = Platform {
            os: Os::Windows,
            arch: Arch::X86_64,
        };
        let win32 = Platform {
            os: Os::Windows,
            arch: Arch::X86,
        };
        assert_eq!(l.native_artifact(win64).unwrap().artifact.path, "p64.jar");
        let n32 = l.native_artifact(win32).unwrap();
        assert_eq!(n32.artifact.path, "p32.jar");
        assert_eq!(
            n32.artifact.name,
            "tv.twitch:twitch-external-platform:4.5:natives-windows-32"
        );
        assert_eq!(n32.extract_exclude, vec!["META-INF/".to_owned()]);
        assert!(l.native_artifact(LINUX64).is_none());
        assert!(l.classpath_artifact().is_none());
    }

    #[test]
    fn legacy_natives_without_downloads_use_maven() {
        let l = lib(json!({
            "name": "org.lwjgl.lwjgl:lwjgl-platform:2.9.1",
            "natives": { "linux": "natives-linux" },
            "sha1": "main-jar-sha1",
            "size": 123
        }));
        let n = l.native_artifact(LINUX64).unwrap();
        assert_eq!(
            n.artifact.path,
            "org/lwjgl/lwjgl/lwjgl-platform/2.9.1/lwjgl-platform-2.9.1-natives-linux.jar"
        );
        assert_eq!(
            n.artifact.sha1, None,
            "main jar's hash must not apply to natives"
        );
        assert_eq!(n.artifact.size, None);
        assert!(l.classpath_artifact().is_none());
    }
}
