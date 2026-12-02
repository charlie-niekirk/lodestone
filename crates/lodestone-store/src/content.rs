//! Content-addressed store for mod jars and other shared files.
//!
//! Layout: `<root>/sha512/<first 2 hex>/<full 128-char hex>`. Files are
//! immutable once inserted; instances get copies (or reflinks) of them.

use crate::atomic::{create_sibling_temp, sync_dir};
use crate::hash::{MultiHasher, hash_file, verify_hashes};
use lodestone_types::{Error, HashAlgo, Hashes, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Leftover `.incoming` temp files (from a crash mid-insert) older than this are removed.
const STALE_INCOMING: Duration = Duration::from_secs(60 * 60);

/// How [`ContentStore::materialize`] produced the destination file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MaterializeMethod {
    /// Copy-on-write clone (APFS `clonefile`, btrfs/XFS `FICLONE`): no data duplicated.
    Reflink,
    /// Plain byte copy (filesystem has no reflink support).
    Copy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObject {
    pub sha512: String,
    pub path: PathBuf,
    pub size: u64,
    /// `false` when the object was already in the store.
    pub inserted: bool,
}

#[derive(Debug, Clone)]
pub struct ContentStore {
    root: PathBuf,
}

fn is_sha512_hex(s: &str) -> bool {
    s.len() == 128 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl ContentStore {
    /// Does not touch the disk except for removing stale temp files left by a
    /// crashed insert (older than an hour).
    pub fn new(root: PathBuf) -> Self {
        let store = Self { root };
        store.clean_incoming(STALE_INCOMING);
        store
    }

    fn clean_incoming(&self, max_age: Duration) {
        let Ok(entries) = std::fs::read_dir(self.root.join(".incoming")) else {
            return;
        };
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|age| age >= max_age);
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Location of an object. Malformed digests map to a path that never exists,
    /// so untrusted input cannot escape the store directory.
    pub fn path_for(&self, sha512: &str) -> PathBuf {
        let base = self.root.join("sha512");
        if !is_sha512_hex(sha512) {
            return base.join("invalid");
        }
        let hex = sha512.to_ascii_lowercase();
        base.join(&hex[..2]).join(hex)
    }

    pub fn contains(&self, sha512: &str) -> bool {
        is_sha512_hex(sha512) && self.path_for(sha512).is_file()
    }

    /// Copy `src` into the store, verifying it against `expected` while copying.
    ///
    /// `expected` needs at least one cryptographic hash (sha1/sha256/sha512);
    /// all that are present must match. The object is filed under its sha512
    /// (computed here when `expected` does not carry one). Nothing is stored
    /// when verification fails.
    pub fn insert_file(&self, src: &Path, expected: &Hashes) -> Result<StoredObject> {
        if expected.strongest().is_none() {
            return Err(Error::Unsupported(
                "content store insert needs at least one of sha1/sha256/sha512".into(),
            ));
        }
        if let Some(want) = expected.sha512.as_deref()
            && self.contains(want)
        {
            let path = self.path_for(want);
            // The object is canonical for this sha512, but the caller's other hashes
            // must still agree with it (a conflicting sha1 means a bad index).
            let mut others = expected.clone();
            others.sha512 = None;
            others.murmur2 = None;
            let mut algos = Vec::new();
            if others.sha1.is_some() {
                algos.push(HashAlgo::Sha1);
            }
            if others.sha256.is_some() {
                algos.push(HashAlgo::Sha256);
            }
            if !algos.is_empty() {
                let actual = hash_file(&path, &algos)?;
                verify_hashes(&path.display().to_string(), &others, &actual)?;
            }
            let size = std::fs::metadata(&path)
                .map_err(|e| Error::io(&path, e))?
                .len();
            return Ok(StoredObject {
                sha512: want.to_ascii_lowercase(),
                path,
                size,
                inserted: false,
            });
        }

        let mut input = std::fs::File::open(src).map_err(|e| Error::io(src, e))?;
        // Temp file lives inside the store so the final rename stays on one filesystem.
        let (mut tmp_file, mut guard) =
            create_sibling_temp(&self.root.join(".incoming").join("object"))?;
        let tmp_path = guard.path().to_path_buf();
        let mut hasher = MultiHasher::for_expected(expected, &[HashAlgo::Sha512]);
        let mut buf = vec![0u8; 256 * 1024];
        let mut size = 0u64;
        loop {
            let n = input.read(&mut buf).map_err(|e| Error::io(src, e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            tmp_file
                .write_all(&buf[..n])
                .map_err(|e| Error::io(&tmp_path, e))?;
            size += n as u64;
        }
        let actual = hasher.finalize();
        verify_hashes(&src.display().to_string(), expected, &actual)?;
        tmp_file.sync_all().map_err(|e| Error::io(&tmp_path, e))?;
        drop(tmp_file);

        let sha512 = actual.sha512.unwrap_or_default();
        let dest = self.path_for(&sha512);
        let inserted = !dest.is_file();
        if inserted {
            let parent = dest.parent().unwrap_or(&self.root);
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
            std::fs::rename(&tmp_path, &dest).map_err(|e| Error::io(&dest, e))?;
            guard.disarm();
            sync_dir(parent);
        }
        // else: identical content already present; guard removes our temp copy.
        Ok(StoredObject {
            sha512,
            path: dest,
            size,
            inserted,
        })
    }

    /// Put the object at `dest` (parents created). Reflinks when the filesystem
    /// supports it, otherwise copies. The destination appears atomically.
    pub fn materialize(&self, sha512: &str, dest: &Path) -> Result<MaterializeMethod> {
        let src = self.path_for(sha512);
        if !self.contains(sha512) {
            return Err(Error::NotFound(format!("content store object {sha512}")));
        }
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        let name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = parent.join(format!(".{name}.tmp-{}", crate::unique_suffix()));
        let method = match reflink_copy::reflink_or_copy(&src, &tmp) {
            Ok(None) => MaterializeMethod::Reflink,
            Ok(Some(_)) => MaterializeMethod::Copy,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(Error::io(&tmp, e));
            }
        };
        // Durable before it appears under its final name, like `atomic_write`.
        let synced = std::fs::OpenOptions::new()
            .write(true)
            .open(&tmp)
            .and_then(|f| f.sync_all());
        if let Err(e) = synced {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::io(&tmp, e));
        }
        if let Err(e) = std::fs::rename(&tmp, dest) {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::io(dest, e));
        }
        sync_dir(parent);
        Ok(method)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash_file;

    fn setup(content: &[u8]) -> (tempfile::TempDir, ContentStore, PathBuf, Hashes) {
        let tmp = tempfile::tempdir().unwrap();
        let store = ContentStore::new(tmp.path().join("store"));
        let src = tmp.path().join("mod.jar");
        std::fs::write(&src, content).unwrap();
        let h = hash_file(&src, &[HashAlgo::Sha1, HashAlgo::Sha512]).unwrap();
        (tmp, store, src, h)
    }

    #[test]
    fn insert_layout_and_dedupe() {
        let (_tmp, store, src, h) = setup(b"jar bytes");
        let sha512 = h.sha512.clone().unwrap();
        let obj = store.insert_file(&src, &h).unwrap();
        assert!(obj.inserted);
        assert_eq!(obj.size, 9);
        assert_eq!(obj.path, store.path_for(&sha512));
        assert!(
            obj.path
                .ends_with(format!("sha512/{}/{sha512}", &sha512[..2]))
        );
        assert!(store.contains(&sha512));
        assert!(!store.insert_file(&src, &h).unwrap().inserted);
        // Only the object remains: no leftover incoming files.
        let incoming = std::fs::read_dir(store.root().join(".incoming")).unwrap();
        assert_eq!(incoming.count(), 0);
    }

    #[test]
    fn insert_with_only_sha1_computes_sha512() {
        let (_tmp, store, src, h) = setup(b"abc");
        let obj = store
            .insert_file(&src, &Hashes::sha1(h.sha1.clone().unwrap()))
            .unwrap();
        assert_eq!(Some(obj.sha512), h.sha512);
    }

    #[test]
    fn insert_rejects_wrong_hash_and_stores_nothing() {
        let (_tmp, store, src, h) = setup(b"real");
        let mut bad = h.clone();
        bad.sha1 = Some("0".repeat(40));
        let err = store.insert_file(&src, &bad).unwrap_err();
        assert!(matches!(err, Error::HashMismatch { .. }), "{err:?}");
        assert!(!store.contains(h.sha512.as_deref().unwrap()));
        assert!(!store.root().join("sha512").exists());

        let err = store
            .insert_file(&src, &Hashes::sha512("ab".repeat(64)))
            .unwrap_err();
        assert!(matches!(err, Error::HashMismatch { .. }));
        assert!(matches!(
            store.insert_file(&src, &Hashes::default()),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn materialize_copies_content_atomically() {
        let (tmp, store, src, h) = setup(b"payload");
        let sha512 = store.insert_file(&src, &h).unwrap().sha512;
        let dest = tmp.path().join("inst/mods/mod.jar");
        let _method = store.materialize(&sha512, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"payload");
        // Overwrites an existing file.
        std::fs::write(&dest, b"old").unwrap();
        store.materialize(&sha512, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"payload");
        assert_eq!(
            std::fs::read_dir(dest.parent().unwrap()).unwrap().count(),
            1
        );
        // The store copy is independent of the materialized file.
        std::fs::write(&dest, b"changed").unwrap();
        assert_eq!(std::fs::read(store.path_for(&sha512)).unwrap(), b"payload");
    }

    #[test]
    fn existing_object_still_checks_other_hashes() {
        let (_tmp, store, src, h) = setup(b"jar bytes");
        store.insert_file(&src, &h).unwrap();
        // Same sha512, but a sha1 that does not belong to this content.
        let conflicting = Hashes {
            sha1: Some("0".repeat(40)),
            sha512: h.sha512.clone(),
            ..Default::default()
        };
        let err = store.insert_file(&src, &conflicting).unwrap_err();
        assert!(matches!(err, Error::HashMismatch { .. }), "{err:?}");
        // Agreeing hashes (and sha512 alone) are fine.
        assert!(!store.insert_file(&src, &h).unwrap().inserted);
        let only512 = Hashes::sha512(h.sha512.clone().unwrap());
        assert!(!store.insert_file(&src, &only512).unwrap().inserted);
    }

    #[test]
    fn stale_incoming_files_are_cleaned() {
        let tmp = tempfile::tempdir().unwrap();
        let incoming = tmp.path().join("store/.incoming");
        std::fs::create_dir_all(&incoming).unwrap();
        let old = incoming.join("old");
        let fresh = incoming.join("fresh");
        std::fs::write(&old, b"x").unwrap();
        std::fs::write(&fresh, b"x").unwrap();
        let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();
        let _store = ContentStore::new(tmp.path().join("store"));
        assert!(!old.exists());
        assert!(fresh.exists());
    }

    #[test]
    fn missing_and_malformed_digests() {
        let (tmp, store, _src, _h) = setup(b"x");
        let dest = tmp.path().join("out");
        assert!(matches!(
            store.materialize(&"a".repeat(128), &dest),
            Err(Error::NotFound(_))
        ));
        assert!(!store.contains("../../etc/passwd"));
        assert!(store.path_for("../../etc/passwd").starts_with(store.root()));
        assert!(store.materialize("../x", &dest).is_err());
        assert!(!dest.exists());
    }
}
