//! Blocking file work for the install: natives extraction and legacy asset copies.
//! Call these from `spawn_blocking`.

use lodestone_meta::{AssetIndex, NativeArtifact};
use lodestone_store::unique_suffix;
use lodestone_types::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// Marker written last into a natives directory: which jars it was extracted from.
pub const NATIVES_MARKER: &str = ".lodestone-natives.json";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct NativesMarker {
    /// `(path under libraries/, sha1)` of every native jar, in order.
    jars: Vec<(String, Option<String>)>,
    exclude: Vec<Vec<String>>,
}

fn marker_for(natives: &[NativeArtifact]) -> NativesMarker {
    NativesMarker {
        jars: natives
            .iter()
            .map(|n| (n.artifact.path.clone(), n.artifact.sha1.clone()))
            .collect(),
        exclude: natives.iter().map(|n| n.extract_exclude.clone()).collect(),
    }
}

/// An exclusive lock on `path` (created if needed) for the lifetime of the value. Held across
/// processes, so a UI and a CLI launching the same instance never extract into each other.
pub(crate) struct FileLock {
    _file: File,
}

impl FileLock {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|e| Error::io(path, e))?;
        file.lock().map_err(|e| Error::io(path, e))?;
        Ok(Self { _file: file })
    }
}

/// `true` when `rel` is a plain relative path (no `..`, no root, no prefix).
pub(crate) fn is_safe_relative(rel: &str) -> bool {
    let p = Path::new(rel);
    !rel.is_empty()
        && p.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Extracts the native jars (`libraries/<path>`) into `dest`, honouring each jar's
/// `extract.exclude` prefixes. Entries whose names would escape `dest` are skipped.
///
/// Idempotent: when `dest` already holds a complete extraction of the same jars (its marker
/// matches) nothing is touched. Otherwise everything is extracted into a fresh sibling
/// directory, which then replaces `dest`, so a crash or a concurrent launch never sees a
/// half-written directory. Always leaves `dest` existing (modern versions point
/// `java.library.path` there and LWJGL extracts into it).
///
/// Returns whether anything was extracted.
pub fn extract_natives(natives: &[NativeArtifact], libraries: &Path, dest: &Path) -> Result<bool> {
    let parent = dest
        .parent()
        .ok_or_else(|| Error::other(format!("{} has no parent", dest.display())))?;
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "natives".into());
    let _lock = FileLock::acquire(&parent.join(format!(".{name}.lock")))?;
    sweep(parent, &name);

    let wanted = marker_for(natives);
    let marker_path = dest.join(NATIVES_MARKER);
    if let Ok(bytes) = std::fs::read(&marker_path)
        && serde_json::from_slice::<NativesMarker>(&bytes).is_ok_and(|m| m == wanted)
    {
        return Ok(false);
    }

    let staging = parent.join(format!(".{name}-staging-{}", unique_suffix()));
    let result = (|| {
        std::fs::create_dir_all(&staging).map_err(|e| Error::io(&staging, e))?;
        for native in natives {
            let jar = libraries.join(&native.artifact.path);
            extract_jar(&jar, &staging, &native.extract_exclude)?;
        }
        let marker = serde_json::to_vec_pretty(&wanted).map_err(|e| Error::other(e.to_string()))?;
        let marker_tmp = staging.join(NATIVES_MARKER);
        let mut f = File::create(&marker_tmp).map_err(|e| Error::io(&marker_tmp, e))?;
        f.write_all(&marker)
            .and_then(|()| f.sync_all())
            .map_err(|e| Error::io(&marker_tmp, e))?;
        drop(f);
        // Swap: move the old directory aside, the new one in, then delete the old one.
        let old = parent.join(format!(".{name}-old-{}", unique_suffix()));
        let had_old = match std::fs::rename(dest, &old) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(Error::io(dest, e)),
        };
        std::fs::rename(&staging, dest).map_err(|e| Error::io(dest, e))?;
        if had_old {
            let _ = std::fs::remove_dir_all(&old);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result.map(|()| true)
}

/// Removes staging/old directories an interrupted extraction left behind. Lock held.
fn sweep(parent: &Path, name: &str) {
    let prefixes = [format!(".{name}-staging-"), format!(".{name}-old-")];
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

fn extract_jar(jar: &Path, dest: &Path, exclude: &[String]) -> Result<()> {
    let file = File::open(jar).map_err(|e| Error::io(jar, e))?;
    let mut zip =
        zip::ZipArchive::new(file).map_err(|e| Error::parse(jar.display().to_string(), e))?;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| Error::parse(jar.display().to_string(), e))?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = String::from_utf8_lossy(entry.name_raw()).into_owned();
        if exclude
            .iter()
            .any(|prefix| raw_name.starts_with(prefix.as_str()))
        {
            continue;
        }
        let Some(rel) = entry.enclosed_name() else {
            tracing::warn!(jar = %jar.display(), entry = %raw_name, "skipping native entry with an unsafe path");
            continue;
        };
        let out = dest.join(rel);
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).map_err(|e| Error::io(p, e))?;
        }
        let mut f = File::create(&out).map_err(|e| Error::io(&out, e))?;
        std::io::copy(&mut entry, &mut f).map_err(|e| Error::io(&out, e))?;
        // Durable before the marker can claim the directory is complete.
        f.sync_all().map_err(|e| Error::io(&out, e))?;
    }
    Ok(())
}

/// Copies asset objects to their legacy names under `target` (`assets/virtual/<id>/` for
/// `virtual` indexes, `<game dir>/resources/` for `map_to_resources`).
///
/// A file already there with the right size is kept. Each copy goes through a unique temp
/// file and a rename, so concurrent installs sharing `target` never see partial files.
/// Names that would escape `target` are skipped. Returns the number of files copied.
pub fn map_legacy_assets(index: &AssetIndex, objects: &Path, target: &Path) -> Result<usize> {
    let mut copied = 0;
    for (name, obj) in &index.objects {
        if !is_safe_relative(name) {
            tracing::warn!(asset = %name, "skipping asset with an unsafe name");
            continue;
        }
        let dest = target.join(name);
        if std::fs::metadata(&dest).is_ok_and(|m| m.is_file() && m.len() == obj.size) {
            continue;
        }
        let src = objects.join(obj.path());
        copy_atomic(&src, &dest)?;
        copied += 1;
    }
    Ok(copied)
}

fn copy_atomic(src: &Path, dest: &Path) -> Result<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| Error::other(format!("{} has no parent", dest.display())))?;
    std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    let mut tmp_name = dest.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(".part-{}", unique_suffix()));
    let tmp: PathBuf = parent.join(tmp_name);
    let result = (|| {
        let mut input = File::open(src).map_err(|e| Error::io(src, e))?;
        let mut out = File::create(&tmp).map_err(|e| Error::io(&tmp, e))?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = input.read(&mut buf).map_err(|e| Error::io(src, e))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| Error::io(&tmp, e))?;
        }
        out.sync_all().map_err(|e| Error::io(&tmp, e))?;
        drop(out);
        std::fs::rename(&tmp, dest).map_err(|e| Error::io(dest, e))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestone_meta::LibraryArtifact;
    use zip::write::SimpleFileOptions;

    fn write_jar(path: &Path, entries: &[(&str, &[u8])]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut z = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, data) in entries {
            if name.ends_with('/') {
                z.add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
            } else {
                z.start_file(*name, SimpleFileOptions::default()).unwrap();
                z.write_all(data).unwrap();
            }
        }
        z.finish().unwrap();
    }

    fn native(path: &str, exclude: &[&str]) -> NativeArtifact {
        NativeArtifact {
            artifact: LibraryArtifact {
                path: path.into(),
                url: None,
                sha1: Some("abc".into()),
                size: None,
                name: "g:a:1:natives-osx".into(),
                sha256: None,
                sha512: None,
            },
            extract_exclude: exclude.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(base, &p, out);
                } else {
                    out.push(
                        p.strip_prefix(base)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    #[test]
    fn natives_honour_excludes_and_skip_unsafe_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let libs = tmp.path().join("libraries");
        write_jar(
            &libs.join("a/lwjgl.jar"),
            &[
                ("META-INF/", b""),
                ("META-INF/MANIFEST.MF", b"m"),
                ("META-INF/sig.SF", b"s"),
                ("liblwjgl.dylib", b"lwjgl"),
                ("macos/arm64/libglfw.dylib", b"glfw"),
                ("../escape.dylib", b"evil"),
            ],
        );
        write_jar(
            &libs.join("b/openal.jar"),
            &[("META-INF/MANIFEST.MF", b"m2"), ("libopenal.dylib", b"al")],
        );
        // The traversal entry really is in the jar (the writer did not sanitise it).
        let jar = zip::ZipArchive::new(File::open(libs.join("a/lwjgl.jar")).unwrap()).unwrap();
        assert!(
            jar.file_names()
                .any(|n| n.is_ok_and(|n| n == "../escape.dylib"))
        );
        let dest = tmp.path().join("inst/natives");
        let natives = [
            native("a/lwjgl.jar", &["META-INF/"]),
            // No excludes: META-INF is extracted for this one.
            native("b/openal.jar", &[]),
        ];
        assert!(extract_natives(&natives, &libs, &dest).unwrap());
        assert_eq!(
            listing(&dest),
            vec![
                NATIVES_MARKER,
                "META-INF/MANIFEST.MF",
                "liblwjgl.dylib",
                "libopenal.dylib",
                "macos/arm64/libglfw.dylib",
            ]
        );
        assert_eq!(
            std::fs::read(dest.join("META-INF/MANIFEST.MF")).unwrap(),
            b"m2"
        );
        assert!(!tmp.path().join("inst/escape.dylib").exists());
        assert!(!tmp.path().join("escape.dylib").exists());

        // Second run: marker matches, nothing touched (a file the game added survives).
        std::fs::write(dest.join("extracted-by-game.dylib"), b"x").unwrap();
        assert!(!extract_natives(&natives, &libs, &dest).unwrap());
        assert!(dest.join("extracted-by-game.dylib").exists());

        // Different set: the directory is rebuilt from scratch, no leftovers next to it.
        assert!(extract_natives(&natives[..1], &libs, &dest).unwrap());
        assert!(!dest.join("libopenal.dylib").exists());
        let siblings: Vec<_> = std::fs::read_dir(tmp.path().join("inst"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.ends_with(".lock"))
            .collect();
        assert_eq!(siblings, vec!["natives"]);
    }

    #[test]
    fn empty_natives_still_create_the_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("natives");
        extract_natives(&[], tmp.path(), &dest).unwrap();
        assert!(dest.is_dir());
    }

    #[test]
    fn missing_jar_fails_and_keeps_old_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("natives");
        extract_natives(&[], tmp.path(), &dest).unwrap();
        assert!(extract_natives(&[native("nope.jar", &[])], tmp.path(), &dest).is_err());
        assert!(dest.join(NATIVES_MARKER).is_file());
        let n = std::fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(n, 2, "natives + lock file only");
    }

    #[test]
    fn legacy_assets_are_copied_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        let objects = tmp.path().join("objects");
        let index = AssetIndex::parse(
            br#"{"virtual": true, "objects": {
                "READ_ME_I_AM_VERY_IMPORTANT.txt": {"hash": "0d000710b71ca9aafabd8f587768431d0b560b32", "size": 3},
                "icons/icon_16x16.png": {"hash": "bdf48ef6b5d0d23bbb02e17d04865216179f510a", "size": 4},
                "../../outside.txt": {"hash": "bdf48ef6b5d0d23bbb02e17d04865216179f510a", "size": 4}
            }}"#,
        )
        .unwrap();
        for obj in index.objects.values() {
            let p = objects.join(obj.path());
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, &b"abcd"[..obj.size as usize]).unwrap();
        }
        let target = tmp.path().join("assets/virtual/legacy");
        assert_eq!(map_legacy_assets(&index, &objects, &target).unwrap(), 2);
        assert_eq!(
            listing(&target),
            vec!["READ_ME_I_AM_VERY_IMPORTANT.txt", "icons/icon_16x16.png"]
        );
        assert_eq!(
            std::fs::read(target.join("icons/icon_16x16.png")).unwrap(),
            b"abcd"
        );
        assert!(!tmp.path().join("outside.txt").exists());
        assert!(!tmp.path().join("assets/outside.txt").exists());
        // Idempotent.
        assert_eq!(map_legacy_assets(&index, &objects, &target).unwrap(), 0);
    }

    #[test]
    fn safe_relative_paths() {
        assert!(is_safe_relative("a/b.png"));
        assert!(!is_safe_relative("../a"));
        assert!(!is_safe_relative("/etc/passwd"));
        assert!(!is_safe_relative(""));
    }
}
