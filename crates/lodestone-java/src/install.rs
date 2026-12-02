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

/// `<parent>/.<platform>.lock`: the cross-process lock file for one install directory. It sits
/// next to the install (dot-prefixed, so discovery ignores it) and is never deleted.
fn lock_path(dest: &Path) -> Result<PathBuf> {
    let (parent, name) = split_dest(dest)?;
    Ok(parent.join(format!(".{name}.lock")))
}

fn split_dest(dest: &Path) -> Result<(&Path, String)> {
    let parent = dest
        .parent()
        .ok_or_else(|| Error::other("install directory has no parent"))?;
    let name = dest
        .file_name()
        .ok_or_else(|| Error::other("install directory has no name"))?
        .to_string_lossy()
        .into_owned();
    Ok((parent, name))
}

/// An exclusive advisory lock on one install directory, held across processes (GUI, CLI, a
/// second launcher) until dropped.
#[derive(Debug)]
pub struct DirLock {
    _file: std::fs::File,
}

impl DirLock {
    /// Wait for the lock without blocking the async runtime.
    pub async fn acquire(dest: &Path) -> Result<Self> {
        let path = lock_path(dest)?;
        tokio::task::spawn_blocking(move || {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .map_err(|e| Error::io(&path, e))?;
            file.lock().map_err(|e| Error::io(&path, e))?;
            Ok(Self { _file: file })
        })
        .await
        .map_err(|e| Error::other(format!("lock task failed: {e}")))?
    }
}

/// Remove scratch directories an earlier, interrupted install of *this* `dest` left behind
/// (`.staging-<name>-*`, `.old-<name>-*`). Call only while holding the [`DirLock`] for `dest`;
/// other installs in the same parent use other names and are untouched.
pub fn sweep_leftovers(dest: &Path) {
    let Ok((parent, name)) = split_dest(dest) else {
        return;
    };
    let prefixes = [format!(".staging-{name}-"), format!(".old-{name}-")];
    let Ok(rd) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in rd.flatten() {
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if prefixes.iter().any(|p| file_name.starts_with(p.as_str())) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// A uniquely named scratch directory next to the final install location. Removed on drop
/// unless it was moved into place with [`Staging::commit`], so failures and cancellation
/// leave nothing behind (and concurrent installs never share files).
pub struct Staging {
    path: PathBuf,
    /// Final install directory this is staged for.
    dest: PathBuf,
    armed: bool,
}

impl Staging {
    pub fn new(dest: &Path) -> Result<Self> {
        let (parent, name) = split_dest(dest)?;
        let path = parent.join(format!(".staging-{name}-{}", unique_suffix()));
        std::fs::create_dir_all(&path).map_err(|e| Error::io(&path, e))?;
        Ok(Self {
            path,
            dest: dest.to_path_buf(),
            armed: true,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Replace the destination with this directory. An existing destination is moved aside
    /// first and deleted only once the new one is in place; if moving the new one in fails,
    /// the old one is put back.
    pub fn commit(mut self) -> Result<()> {
        let dest = self.dest.clone();
        let (parent, name) = split_dest(&dest)?;
        std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        let mut old = None;
        if std::fs::symlink_metadata(&dest).is_ok() {
            let aside = parent.join(format!(".old-{name}-{}", unique_suffix()));
            std::fs::rename(&dest, &aside).map_err(|e| Error::io(&dest, e))?;
            old = Some(aside);
        }
        if let Err(e) = std::fs::rename(&self.path, &dest) {
            if let Some(aside) = &old
                && let Err(restore) = std::fs::rename(aside, &dest)
            {
                tracing::error!(
                    "could not restore {} from {}: {restore}",
                    dest.display(),
                    aside.display()
                );
            }
            return Err(Error::io(&dest, e));
        }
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
        let dest = tmp.path().join("c/linux");
        let s = Staging::new(&dest).unwrap();
        let p = s.path().to_path_buf();
        assert!(p.is_dir());
        drop(s);
        assert!(!p.exists());

        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("stale"), "x").unwrap();
        let s = Staging::new(&dest).unwrap();
        std::fs::write(s.path().join("fresh"), "y").unwrap();
        s.commit().unwrap();
        assert!(dest.join("fresh").is_file());
        assert!(!dest.join("stale").exists());
        // Nothing but the install and its parent's lock-free layout is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path().join("c"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("linux")]);
    }

    #[test]
    fn a_failed_commit_puts_the_old_install_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("c/linux");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("old"), "keep me").unwrap();
        let s = Staging::new(&dest).unwrap();
        // Make the second rename fail: the staged directory vanishes.
        std::fs::remove_dir_all(s.path()).unwrap();
        assert!(s.commit().is_err());
        assert_eq!(std::fs::read(dest.join("old")).unwrap(), b"keep me");
        let names: Vec<String> = std::fs::read_dir(tmp.path().join("c"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["linux".to_owned()], "{names:?}");
    }

    #[test]
    fn sweep_removes_only_this_destinations_leftovers() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("c");
        let dest = parent.join("linux");
        for d in [
            ".staging-linux-a",
            ".old-linux-b",
            ".staging-mac-os-c",
            "linux",
            "mac-os",
        ] {
            std::fs::create_dir_all(parent.join(d)).unwrap();
        }
        sweep_leftovers(&dest);
        let mut names: Vec<String> = std::fs::read_dir(&parent)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, [".staging-mac-os-c", "linux", "mac-os"]);
    }

    #[tokio::test]
    async fn dir_lock_excludes_other_holders() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("c/linux");
        let first = DirLock::acquire(&dest).await.unwrap();
        // A second open file description (what another process would have) cannot lock it.
        let other = std::fs::File::options()
            .write(true)
            .open(lock_path(&dest).unwrap())
            .unwrap();
        assert!(matches!(
            other.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(first);
        // Blocking, not try_lock: another test thread forking a child can briefly keep the
        // descriptor (and so the lock) alive until the child execs.
        other.lock().unwrap();
    }
}
