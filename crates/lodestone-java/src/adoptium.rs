//! Eclipse Temurin (Adoptium API v3): the fallback where Mojang publishes no runtime.

use crate::install::{link_stays_inside, safe_relative};
use lodestone_types::{Arch, Error, Hashes, Os, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const ADOPTIUM_API_URL: &str = "https://api.adoptium.net";

/// Directory prefix under `java/` for Temurin installs (`java/temurin-21/<os>-<arch>/`).
pub const DIR_PREFIX: &str = "temurin-";

/// The API's names for an OS and architecture; `None` for combinations Temurin has no builds of.
pub fn api_names(os: Os, arch: Arch) -> Option<(&'static str, &'static str)> {
    let os = match os {
        Os::MacOs => "mac",
        Os::Linux => "linux",
        Os::Windows => "windows",
        _ => return None,
    };
    let arch = match arch {
        Arch::X86_64 => "x64",
        Arch::Aarch64 => "aarch64",
        Arch::X86 => "x32",
        Arch::Arm => "arm",
        _ => return None,
    };
    Some((os, arch))
}

/// `…/v3/assets/latest/<major>/hotspot?…` for a JRE.
pub fn latest_url(base: &str, major: u32, os: Os, arch: Arch) -> Result<String> {
    let (os, arch) = api_names(os, arch)
        .ok_or_else(|| Error::Unsupported(format!("Temurin has no builds for {os:?}/{arch:?}")))?;
    Ok(format!(
        "{}/v3/assets/latest/{major}/hotspot?architecture={arch}&image_type=jre&os={os}&vendor=eclipse",
        base.trim_end_matches('/')
    ))
}

/// The one release to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptiumRelease {
    pub url: String,
    pub sha256: String,
    pub size: u64,
    /// `21.0.13.1+2-LTS`.
    pub version: String,
    pub file_name: String,
}

#[derive(Deserialize)]
struct Asset {
    binary: Binary,
    version: AssetVersion,
}
#[derive(Deserialize)]
struct Binary {
    image_type: String,
    package: Package,
}
#[derive(Deserialize)]
struct Package {
    checksum: String,
    link: String,
    name: String,
    size: u64,
}
#[derive(Deserialize)]
struct AssetVersion {
    openjdk_version: String,
}

/// Pick the JRE from an `assets/latest` response. Empty when Temurin has no such build
/// (for example Java 8 on Apple Silicon).
pub fn select_release(json: &[u8]) -> Result<Option<AdoptiumRelease>> {
    let assets: Vec<Asset> =
        serde_json::from_slice(json).map_err(|e| Error::parse("Adoptium response", e))?;
    Ok(assets
        .into_iter()
        .find(|a| a.binary.image_type == "jre")
        .map(|a| AdoptiumRelease {
            url: a.binary.package.link,
            sha256: a.binary.package.checksum.to_ascii_lowercase(),
            size: a.binary.package.size,
            version: a.version.openjdk_version,
            file_name: a.binary.package.name,
        }))
}

impl AdoptiumRelease {
    pub fn hashes(&self) -> Hashes {
        Hashes {
            sha256: Some(self.sha256.clone()),
            ..Hashes::default()
        }
    }
}

/// Extract a `.tar.gz` into `dest`, dropping the archive's single top-level directory
/// (`jdk-21.0.13+2-jre/…` on Linux, `jdk-21.0.13+2-jre/Contents/Home/…` on macOS).
///
/// Entries are confined to `dest`: paths with `..` or absolute paths are refused, as are
/// symlinks pointing outside it and hard links.
pub fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<()> {
    let file = std::fs::File::open(archive).map_err(|e| Error::io(archive, e))?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    tar.set_preserve_permissions(true);
    let entries = tar
        .entries()
        .map_err(|e| Error::parse(archive.display().to_string(), e))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| Error::parse(archive.display().to_string(), e))?;
        let raw = entry
            .path()
            .map_err(|e| Error::parse(archive.display().to_string(), e))?
            .into_owned();
        let mut components = raw.components();
        let _top = components.next();
        let stripped: PathBuf = components.collect();
        if stripped.as_os_str().is_empty() {
            continue; // the top-level directory itself
        }
        let rel = safe_relative(&stripped.to_string_lossy())?;
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            reject_symlinked_ancestors(dest, parent)?;
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| Error::io(&target, e))?;
        } else if kind.is_symlink() {
            let link = entry
                .link_name()
                .map_err(|e| Error::parse(archive.display().to_string(), e))?
                .ok_or_else(|| {
                    Error::parse(archive.display().to_string(), "symlink without target")
                })?
                .to_string_lossy()
                .into_owned();
            if !link_stays_inside(&rel, &link) {
                return Err(Error::Parse {
                    what: archive.display().to_string(),
                    message: format!(
                        "symlink {} points outside the runtime ({link})",
                        rel.display()
                    ),
                });
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link, &target).map_err(|e| Error::io(&target, e))?;
            #[cfg(not(unix))]
            return Err(Error::Unsupported("symlinks in runtime archives".into()));
        } else if kind.is_file() {
            entry.unpack(&target).map_err(|e| Error::io(&target, e))?;
        } else if kind.is_hard_link() {
            return Err(Error::Unsupported(format!(
                "hard link {} in a runtime archive",
                rel.display()
            )));
        } else if kind.is_pax_global_extensions() {
            // Metadata only (comment/hash); carries no files.
        } else {
            return Err(Error::Unsupported(format!(
                "{} in the runtime archive is a {kind:?} entry, which is not supported",
                rel.display()
            )));
        }
    }
    Ok(())
}

/// A file may not be written under a directory that is really a symlink.
fn reject_symlinked_ancestors(root: &Path, dir: &Path) -> Result<()> {
    let mut cur = dir;
    while cur != root {
        if std::fs::symlink_metadata(cur).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(Error::Parse {
                what: "runtime archive".into(),
                message: format!("{} is reached through a symlink", cur.display()),
            });
        }
        match cur.parent() {
            Some(p) if p.starts_with(root) => cur = p,
            _ => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn linux_aarch64_selection_from_a_real_response() {
        let url = latest_url(ADOPTIUM_API_URL, 21, Os::Linux, Arch::Aarch64).unwrap();
        assert_eq!(
            url,
            "https://api.adoptium.net/v3/assets/latest/21/hotspot?architecture=aarch64&image_type=jre&os=linux&vendor=eclipse"
        );
        let r = select_release(&fixture("adoptium_21_linux_aarch64.json"))
            .unwrap()
            .unwrap();
        assert_eq!(r.version, "21.0.13.1+2-LTS");
        assert_eq!(
            r.file_name,
            "OpenJDK21U-jre_aarch64_linux_hotspot_21.0.13.1_2.tar.gz"
        );
        assert_eq!(r.size, 51_283_573);
        assert_eq!(
            r.sha256,
            "52bc58323d9266538a6361a3cf8365fc1186dd9510d7f33f623681c4aabb7e72"
        );
        assert!(r.url.ends_with("_2.tar.gz"));
    }

    #[test]
    fn no_build_is_none() {
        // Real answer for Java 8 JRE on Apple Silicon.
        assert_eq!(
            select_release(&fixture("adoptium_8_mac_aarch64_empty.json")).unwrap(),
            None
        );
        assert!(select_release(b"nope").is_err());
    }

    #[test]
    fn api_names_cover_the_platforms() {
        assert_eq!(
            api_names(Os::MacOs, Arch::Aarch64),
            Some(("mac", "aarch64"))
        );
        assert_eq!(
            api_names(Os::Windows, Arch::X86_64),
            Some(("windows", "x64"))
        );
        assert_eq!(api_names(Os::Linux, Arch::X86), Some(("linux", "x32")));
    }

    fn tar_gz(build: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>)) -> Vec<u8> {
        let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut b = tar::Builder::new(enc);
        build(&mut b);
        b.into_inner().unwrap().finish().unwrap()
    }

    fn add_file(
        b: &mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>,
        path: &str,
        body: &[u8],
        mode: u32,
    ) {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(mode);
        h.set_entry_type(tar::EntryType::Regular);
        b.append_data(&mut h, path, body).unwrap();
    }

    fn add_link(b: &mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>, path: &str, target: &str) {
        let mut h = tar::Header::new_gnu();
        h.set_size(0);
        h.set_mode(0o777);
        h.set_entry_type(tar::EntryType::Symlink);
        b.append_link(&mut h, path, target).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn extracts_stripping_the_top_directory_with_modes_and_links() {
        use std::os::unix::fs::PermissionsExt;
        let bytes = tar_gz(|b| {
            let mut d = tar::Header::new_gnu();
            d.set_entry_type(tar::EntryType::Directory);
            d.set_mode(0o755);
            d.set_size(0);
            b.append_data(&mut d, "jdk-21+1-jre/", std::io::empty())
                .unwrap();
            add_file(b, "jdk-21+1-jre/bin/java", b"#!/bin/sh\n", 0o755);
            add_file(b, "jdk-21+1-jre/release", b"JAVA_VERSION=21\n", 0o644);
            add_link(b, "jdk-21+1-jre/bin/java21", "java");
        });
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("a.tar.gz");
        std::fs::write(&archive, bytes).unwrap();
        let out = tmp.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        extract_tar_gz(&archive, &out).unwrap();
        let mode = std::fs::metadata(out.join("bin/java"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(
            std::fs::read(out.join("release")).unwrap(),
            b"JAVA_VERSION=21\n"
        );
        assert_eq!(
            std::fs::read_link(out.join("bin/java21")).unwrap(),
            Path::new("java")
        );
        assert!(!out.join("jdk-21+1-jre").exists());
    }

    #[test]
    fn unsupported_entry_types_are_errors_not_skipped() {
        for kind in [
            tar::EntryType::Fifo,
            tar::EntryType::Char,
            tar::EntryType::GNUSparse,
        ] {
            let bytes = tar_gz(|b| {
                let mut h = tar::Header::new_gnu();
                h.set_size(0);
                h.set_mode(0o644);
                h.set_entry_type(kind);
                b.append_data(&mut h, "top/odd", std::io::empty()).unwrap();
            });
            let tmp = tempfile::tempdir().unwrap();
            let archive = tmp.path().join("a.tar.gz");
            std::fs::write(&archive, bytes).unwrap();
            let out = tmp.path().join("out");
            std::fs::create_dir_all(&out).unwrap();
            let err = extract_tar_gz(&archive, &out).unwrap_err();
            // (A bare sparse header is already rejected as malformed by the tar reader.)
            let ok = match kind {
                tar::EntryType::GNUSparse => {
                    matches!(err, Error::Unsupported(_) | Error::Parse { .. })
                }
                _ => matches!(err, Error::Unsupported(_)),
            };
            assert!(ok, "{kind:?}: {err}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_escaping_archives() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let cases: Vec<(&str, Vec<u8>)> = vec![
            (
                "symlink out",
                tar_gz(|b| add_link(b, "top/evil", "../../../etc/passwd")),
            ),
            (
                "absolute symlink",
                tar_gz(|b| add_link(b, "top/evil", "/etc/passwd")),
            ),
            (
                "through a symlink",
                tar_gz(|b| {
                    add_link(b, "top/a/l", "..");
                    add_file(b, "top/a/l/x", b"x", 0o644);
                }),
            ),
        ];
        for (name, bytes) in cases {
            let archive = tmp.path().join("a.tar.gz");
            std::fs::write(&archive, bytes).unwrap();
            assert!(extract_tar_gz(&archive, &out).is_err(), "{name}");
            assert!(!out.join("x").exists(), "{name}");
        }
    }
}
