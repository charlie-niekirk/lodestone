//! Mojang's runtime index (`all.json`) and per-runtime file manifests.

use lodestone_types::{Arch, Error, Os, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};

/// Where Mojang publishes the list of runtimes per platform and component.
pub const MOJANG_RUNTIME_INDEX_URL: &str = "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

/// `platform → component → [entry]` (the arrays are empty when a platform has no such runtime).
///
/// Parsed leniently: an entry, component or platform Mojang adds in a shape we do not understand
/// is skipped rather than failing selection for every other platform.
#[derive(Debug, Clone, Default)]
pub struct RuntimeIndex {
    platforms: HashMap<String, HashMap<String, Vec<IndexEntry>>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IndexEntry {
    pub manifest: ManifestRef,
    pub version: IndexVersion,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestRef {
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IndexVersion {
    pub name: String,
}

/// Mojang's name for a platform in the index.
pub fn platform_key(os: Os, arch: Arch) -> Option<&'static str> {
    Some(match (os, arch) {
        (Os::MacOs, Arch::X86_64) => "mac-os",
        (Os::MacOs, Arch::Aarch64) => "mac-os-arm64",
        (Os::Linux, Arch::X86_64) => "linux",
        (Os::Linux, Arch::X86) => "linux-i386",
        (Os::Windows, Arch::X86_64) => "windows-x64",
        (Os::Windows, Arch::Aarch64) => "windows-arm64",
        (Os::Windows, Arch::X86) => "windows-x86",
        _ => return None,
    })
}

/// A runtime chosen from the index.
#[derive(Debug, Clone)]
pub struct MojangSelection {
    /// Index platform, also the directory name under `java/<component>/`.
    pub platform: &'static str,
    /// Architecture the runtime is built for. Differs from the one asked for on the Rosetta /
    /// x64-emulation fallback.
    pub arch: Arch,
    pub component: String,
    pub entry: IndexEntry,
}

impl RuntimeIndex {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let root: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| Error::parse("Mojang runtime index", e))?;
        let serde_json::Value::Object(root) = root else {
            return Err(Error::parse(
                "Mojang runtime index",
                "expected a JSON object",
            ));
        };
        let mut platforms = HashMap::new();
        for (platform, components) in root {
            let serde_json::Value::Object(components) = components else {
                tracing::debug!("skipping malformed runtime platform {platform}");
                continue;
            };
            let mut parsed = HashMap::new();
            for (component, entries) in components {
                let serde_json::Value::Array(entries) = entries else {
                    tracing::debug!("skipping malformed runtime {platform}/{component}");
                    continue;
                };
                let valid: Vec<IndexEntry> = entries
                    .into_iter()
                    .filter_map(|e| match serde_json::from_value(e) {
                        Ok(entry) => Some(entry),
                        Err(err) => {
                            tracing::debug!(
                                "skipping malformed entry {platform}/{component}: {err}"
                            );
                            None
                        }
                    })
                    .collect();
                parsed.insert(component, valid);
            }
            platforms.insert(platform, parsed);
        }
        Ok(Self { platforms })
    }

    fn entry(&self, platform: &str, component: &str) -> Option<&IndexEntry> {
        self.platforms.get(platform)?.get(component)?.first()
    }

    /// The runtime for `component` on `os`/`arch`. When Mojang has no build for an ARM host
    /// (`jre-legacy` has no `mac-os-arm64`), fall back to the x86_64 one: the caller sees
    /// `arch == X86_64` and must run it under emulation (Rosetta).
    pub fn select(&self, os: Os, arch: Arch, component: &str) -> Option<MojangSelection> {
        let candidates: &[Arch] = match (os, arch) {
            (Os::MacOs | Os::Windows, Arch::Aarch64) => &[Arch::Aarch64, Arch::X86_64],
            _ => &[arch],
        };
        candidates.iter().find_map(|&arch| {
            let platform = platform_key(os, arch)?;
            Some(MojangSelection {
                platform,
                arch,
                component: component.to_owned(),
                entry: self.entry(platform, component)?.clone(),
            })
        })
    }

    /// Only the exact `os`/`arch` build, with no emulation fallback.
    pub fn select_exact(&self, os: Os, arch: Arch, component: &str) -> Option<MojangSelection> {
        self.select(os, arch, component).filter(|s| s.arch == arch)
    }
}

/// The runtime component Mojang pairs with a Java major version, for version JSONs that do not
/// name one (very old versions have no `javaVersion` at all and run on Java 8).
pub fn component_for_major(major: u32) -> Option<&'static str> {
    Some(match major {
        8 => "jre-legacy",
        16 => "java-runtime-alpha",
        17 => "java-runtime-gamma",
        21 => "java-runtime-delta",
        25 => "java-runtime-epsilon",
        _ => return None,
    })
}

/// A runtime's file list.
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeManifest {
    /// Sorted by path so parents come before children.
    pub files: BTreeMap<String, ManifestFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ManifestFile {
    Directory,
    File {
        #[serde(default)]
        executable: bool,
        downloads: FileDownloads,
    },
    Link {
        target: String,
    },
    /// An entry type from a newer manifest format; installing it is refused.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FileDownloads {
    pub raw: Blob,
    // `lzma` also exists; raw downloads are simpler and need no extra decoder.
}

#[derive(Debug, Clone, Deserialize)]
pub struct Blob {
    pub sha1: String,
    pub size: u64,
    pub url: String,
}

impl RuntimeManifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(|e| Error::parse("Mojang runtime manifest", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> RuntimeIndex {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mojang_all.json");
        RuntimeIndex::parse(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn picks_the_component_for_each_platform() {
        let idx = index();
        let pick = |os, arch, c: &str| idx.select(os, arch, c).map(|s| (s.platform, s.arch));
        assert_eq!(
            pick(Os::Linux, Arch::X86_64, "java-runtime-delta"),
            Some(("linux", Arch::X86_64))
        );
        assert_eq!(
            pick(Os::Linux, Arch::X86, "jre-legacy"),
            Some(("linux-i386", Arch::X86))
        );
        assert_eq!(
            pick(Os::MacOs, Arch::X86_64, "jre-legacy"),
            Some(("mac-os", Arch::X86_64))
        );
        assert_eq!(
            pick(Os::MacOs, Arch::Aarch64, "java-runtime-gamma"),
            Some(("mac-os-arm64", Arch::Aarch64))
        );
        assert_eq!(
            pick(Os::Windows, Arch::X86_64, "java-runtime-epsilon"),
            Some(("windows-x64", Arch::X86_64))
        );
        // Mojang publishes nothing for Linux ARM.
        assert_eq!(pick(Os::Linux, Arch::Aarch64, "java-runtime-delta"), None);
        // Empty arrays and unknown components are "missing".
        assert_eq!(pick(Os::Linux, Arch::X86_64, "minecraft-java-exe"), None);
        assert_eq!(pick(Os::Linux, Arch::X86_64, "no-such-component"), None);
    }

    #[test]
    fn apple_silicon_without_jre_legacy_falls_back_to_x86_64() {
        let idx = index();
        // The fixture is a real recording: mac-os-arm64 has no jre-legacy.
        assert!(idx.entry("mac-os-arm64", "jre-legacy").is_none());
        let s = idx.select(Os::MacOs, Arch::Aarch64, "jre-legacy").unwrap();
        assert_eq!((s.platform, s.arch), ("mac-os", Arch::X86_64));
        assert!(
            idx.select_exact(Os::MacOs, Arch::Aarch64, "jre-legacy")
                .is_none()
        );
        // Components that do exist for arm64 stay native.
        let s = idx
            .select(Os::MacOs, Arch::Aarch64, "java-runtime-delta")
            .unwrap();
        assert_eq!((s.platform, s.arch), ("mac-os-arm64", Arch::Aarch64));
        // Never fall back for the wrong direction: x86_64 hosts do not get ARM builds.
        assert!(idx.select(Os::Linux, Arch::Aarch64, "jre-legacy").is_none());
    }

    #[test]
    fn malformed_parts_are_skipped_not_fatal() {
        let entry = |v: &str| {
            serde_json::json!({
                "manifest": {"sha1": "aa", "size": 1, "url": "https://x/m.json"},
                "version": {"name": v},
            })
        };
        let doc = serde_json::json!({
            "linux": {
                // One bogus entry ahead of a good one, a non-array component, a good component.
                "java-runtime-gamma": [{"manifest": "nope"}, entry("17")],
                "jre-legacy": "surprise",
                "java-runtime-delta": [entry("21")],
            },
            "bogus-platform": "a string",
            "mac-os": {"jre-legacy": [{"version": {}}]},
        });
        let idx = RuntimeIndex::parse(doc.to_string().as_bytes()).unwrap();
        let s = idx
            .select(Os::Linux, Arch::X86_64, "java-runtime-gamma")
            .unwrap();
        assert_eq!(s.entry.version.name, "17");
        assert!(
            idx.select(Os::Linux, Arch::X86_64, "java-runtime-delta")
                .is_some()
        );
        assert!(idx.select(Os::Linux, Arch::X86_64, "jre-legacy").is_none());
        assert!(idx.select(Os::MacOs, Arch::X86_64, "jre-legacy").is_none());
        assert!(RuntimeIndex::parse(b"[]").is_err());
        assert!(RuntimeIndex::parse(b"not json").is_err());
    }

    #[test]
    fn components_by_major() {
        assert_eq!(component_for_major(8), Some("jre-legacy"));
        assert_eq!(component_for_major(21), Some("java-runtime-delta"));
        assert_eq!(component_for_major(11), None);
    }

    #[test]
    fn parses_a_real_runtime_manifest() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/mojang_runtime_manifest.json");
        let m = RuntimeManifest::parse(&std::fs::read(path).unwrap()).unwrap();
        assert!(matches!(m.files["bin"], ManifestFile::Directory));
        assert!(matches!(
            m.files["bin/java"],
            ManifestFile::File {
                executable: true,
                ..
            }
        ));
        assert!(matches!(
            m.files["legal/java.compiler/LICENSE"],
            ManifestFile::Link { .. }
        ));
    }
}
