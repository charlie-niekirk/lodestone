//! Shared installation plumbing: staging directories, the completion marker, path safety and
//! materialising a Mojang runtime manifest.

use crate::mojang::{ManifestFile, RuntimeManifest};
use lodestone_net::{Download, DownloadManager};
use lodestone_store::{atomic_write, unique_suffix};
use lodestone_types::{Error, Hashes, ProgressSink, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// Written last, inside the staging directory, so a runtime directory either has it (complete)
/// or is ignored and replaced.
pub const MARKER_FILE: &str = ".lodestone-runtime.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    /// `mojang` or `adoptium`.
    pub source: String,
    pub component: String,
    /// Index platform / `<os>-<arch>` this was installed for.
    pub platform: String,
    pub version: String,
}

pub fn read_marker(dir: &Path) -> Option<Marker> {
    let bytes = std::fs::read(dir.join(MARKER_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn write_marker(dir: &Path, marker: &Marker) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(marker).map_err(|e| Error::other(e.to_string()))?;
    atomic_write(&dir.join(MARKER_FILE), &bytes)
}

/// A uniquely named scratch directory next to the final install location. Removed on drop
/// unless it was moved into place with [`Staging::commit`], so failures and cancellation
/// leave nothing behind (and concurrent installs never share files).
pub struct Staging {
    path: PathBuf,
    armed: bool,
}

impl Staging {
    pub fn new(java_root: &Path) -> Result<Self> {
        let path = java_root.join(format!(".staging-{}", unique_suffix()));
        std::fs::create_dir_all(&path).map_err(|e| Error::io(&path, e))?;
        Ok(Self { path, armed: true })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Replace `dest` with this directory. An existing `dest` (an older or incomplete install)
    /// is moved aside first and deleted afterwards, so `dest` is never half-written.
    pub fn commit(mut self, dest: &Path) -> Result<()> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        let mut old = None;
        if dest.exists() {
            let aside = self
                .path
                .with_file_name(format!(".old-{}", unique_suffix()));
            std::fs::rename(dest, &aside).map_err(|e| Error::io(dest, e))?;
            old = Some(aside);
        }
        std::fs::rename(&self.path, dest).map_err(|e| Error::io(dest, e))?;
        self.armed = false;
        if let Some(old) = old {
            let _ = std::fs::remove_dir_all(old);
        }
        Ok(())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// A manifest or archive path that stays inside the install directory.
pub fn safe_relative(path: &str) -> Result<PathBuf> {
    let p = Path::new(path);
    let ok = path
        .split('/')
        .all(|c| !c.is_empty() && c != "." && c != "..")
        && p.components().all(|c| matches!(c, Component::Normal(_)))
        && !path.contains('\\')
        && path != MARKER_FILE;
    if ok {
        Ok(p.to_path_buf())
    } else {
        Err(Error::Parse {
            what: "runtime file list".into(),
            message: format!("unsafe path {path:?}"),
        })
    }
}

/// Check that a symlink at `entry` (relative to the install root) pointing at `target` stays
/// inside the root. Deliberately stricter than "resolves inside": `..` may only lead the target
/// (`../java.base/x`), never follow a named component, so a chain of links cannot walk out.
pub fn link_stays_inside(entry: &Path, target: &str) -> bool {
    if target.is_empty() || Path::new(target).is_absolute() {
        return false;
    }
    let mut depth = entry.components().count() as i64 - 1; // directory depth of the link
    let mut seen_name = false;
    for c in Path::new(target).components() {
        match c {
            Component::ParentDir if seen_name => return false,
            Component::ParentDir => depth -= 1,
            Component::Normal(_) => {
                seen_name = true;
                depth += 1;
            }
            Component::CurDir => {}
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// Create everything a Mojang runtime manifest lists inside `root`: directories, downloaded
/// and sha1-verified files (executable bit honoured) and symlinks (created, never downloaded).
pub async fn materialize_manifest(
    manifest: &RuntimeManifest,
    root: &Path,
    downloads: &DownloadManager,
    progress: &ProgressSink,
) -> Result<()> {
    let plan = {
        let manifest = manifest.clone();
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || plan_manifest(&manifest, &root))
            .await
            .map_err(|e| Error::other(format!("planning task failed: {e}")))??
    };
    downloads.download_all(plan.downloads, progress).await?;
    let (executables, links) = (plan.executables, plan.links);
    tokio::task::spawn_blocking(move || finish_manifest(&executables, &links))
        .await
        .map_err(|e| Error::other(format!("finishing task failed: {e}")))?
}

struct Plan {
    downloads: Vec<Download>,
    executables: Vec<PathBuf>,
    links: Vec<(PathBuf, String)>,
}

fn plan_manifest(manifest: &RuntimeManifest, root: &Path) -> Result<Plan> {
    let mut plan = Plan {
        downloads: Vec::new(),
        executables: Vec::new(),
        links: Vec::new(),
    };
    for (rel, file) in &manifest.files {
        let rel_path = safe_relative(rel)?;
        let dest = root.join(&rel_path);
        match file {
            ManifestFile::Directory => {
                std::fs::create_dir_all(&dest).map_err(|e| Error::io(&dest, e))?;
            }
            ManifestFile::File {
                executable,
                downloads,
            } => {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
                }
                plan.downloads.push(Download {
                    url: downloads.raw.url.clone(),
                    dest: dest.clone(),
                    hashes: Hashes::sha1(&downloads.raw.sha1),
                    size: Some(downloads.raw.size),
                });
                if *executable {
                    plan.executables.push(dest);
                }
            }
            ManifestFile::Link { target } => {
                if !link_stays_inside(&rel_path, target) {
                    return Err(Error::Parse {
                        what: "runtime file list".into(),
                        message: format!("link {rel} points outside the runtime ({target})"),
                    });
                }
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
                }
                plan.links.push((dest, target.clone()));
            }
            ManifestFile::Unknown => {
                return Err(Error::Unsupported(format!(
                    "runtime file list entry {rel} has an unknown type"
                )));
            }
        }
    }
    Ok(plan)
}

fn finish_manifest(executables: &[PathBuf], links: &[(PathBuf, String)]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in executables {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| Error::io(path, e))?;
        }
        for (path, target) in links {
            // A file entry and a link entry never share a path, but be safe on retries.
            if std::fs::symlink_metadata(path).is_ok() {
                std::fs::remove_file(path).map_err(|e| Error::io(path, e))?;
            }
            std::os::unix::fs::symlink(target, path).map_err(|e| Error::io(path, e))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = executables; // Windows has no executable bit.
        if !links.is_empty() {
            return Err(Error::Unsupported(
                "runtime symlinks are not supported on this platform".into(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_paths() {
        assert!(safe_relative("bin/java").is_ok());
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a/./b",
            "a\\b",
            MARKER_FILE,
        ] {
            assert!(safe_relative(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn link_targets_must_stay_inside() {
        let e = Path::new("legal/java.compiler/LICENSE");
        assert!(link_stays_inside(e, "../java.base/LICENSE"));
        assert!(link_stays_inside(e, "LICENSE2"));
        assert!(!link_stays_inside(e, "../../../outside"));
        assert!(!link_stays_inside(e, "/etc/passwd"));
        assert!(!link_stays_inside(Path::new("top"), "../x"));
        // `..` after a name could walk out through another link.
        assert!(!link_stays_inside(Path::new("a/l"), "b/../../x"));
        assert!(link_stays_inside(Path::new("top"), "bin/java"));
    }

    #[test]
    fn staging_is_removed_unless_committed() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Staging::new(tmp.path()).unwrap();
        let p = s.path().to_path_buf();
        assert!(p.is_dir());
        drop(s);
        assert!(!p.exists());

        let dest = tmp.path().join("c/linux");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("stale"), "x").unwrap();
        let s = Staging::new(tmp.path()).unwrap();
        std::fs::write(s.path().join("fresh"), "y").unwrap();
        s.commit(&dest).unwrap();
        assert!(dest.join("fresh").is_file());
        assert!(!dest.join("stale").exists());
        // Nothing but the install is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("c")]);
    }
}
