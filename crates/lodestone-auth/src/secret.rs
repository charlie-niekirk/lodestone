//! Where refresh tokens live: the OS credential store, or a 0600 file as fallback.

use crate::config::SECRET_SERVICE;
use lodestone_types::{Error, Result, Secret};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// A key-value store for secrets. Methods are synchronous and may block (an OS
/// keychain can prompt); async callers run them on the blocking pool.
pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Secret>>;
    fn set(&self, key: &str, value: &Secret) -> Result<()>;
    /// Deleting a missing key is not an error.
    fn delete(&self, key: &str) -> Result<()>;
    /// True when secrets are kept in a plain file because no OS store is available;
    /// the UI warns about it.
    fn is_fallback(&self) -> bool;
}

fn lock_poisoned() -> Error {
    Error::other("secret store lock poisoned")
}

/// In-memory store for tests and for embedding.
#[derive(Default)]
pub struct MemoryStore {
    map: Mutex<BTreeMap<String, Secret>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, key: &str) -> Result<Option<Secret>> {
        Ok(self
            .map
            .lock()
            .map_err(|_| lock_poisoned())?
            .get(key)
            .cloned())
    }
    fn set(&self, key: &str, value: &Secret) -> Result<()> {
        self.map
            .lock()
            .map_err(|_| lock_poisoned())?
            .insert(key.to_owned(), value.clone());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<()> {
        self.map.lock().map_err(|_| lock_poisoned())?.remove(key);
        Ok(())
    }
    fn is_fallback(&self) -> bool {
        false
    }
}

/// Fallback store: `<data>/secrets.toml`, created with mode 0600 on Unix.
pub struct FileStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn read(&self) -> Result<BTreeMap<String, Secret>> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str(&text).map_err(|e| {
                // toml errors quote the offending line, which may contain a secret.
                let _ = e;
                Error::parse(self.path.display().to_string(), "invalid secrets file")
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(Error::io(&self.path, e)),
        }
    }

    fn write(&self, map: &BTreeMap<String, Secret>) -> Result<()> {
        let text = toml::to_string(map)
            .map_err(|_| Error::other("could not serialize the secrets file"))?;
        write_private(&self.path, text.as_bytes())
    }
}

/// Atomically write a file that is owner-only from the moment it exists: a sibling
/// temp file created with mode 0600, fsync, rename, fsync the directory. A parent
/// directory created here gets mode 0700.
#[cfg(unix)]
pub(crate) fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    if !parent.exists() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| Error::io(parent, e))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = parent.join(format!(".{name}.tmp-{}", lodestone_store::unique_suffix()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| Error::io(&tmp, e))?;
        file.write_all(bytes).map_err(|e| Error::io(&tmp, e))?;
        file.sync_all().map_err(|e| Error::io(&tmp, e))?;
        drop(file);
        std::fs::rename(&tmp, path).map_err(|e| Error::io(path, e))?;
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Non-Unix: no POSIX modes; the file inherits the data directory's ACLs.
#[cfg(not(unix))]
pub(crate) fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    lodestone_store::atomic_write(path, bytes)
}

impl SecretStore for FileStore {
    fn get(&self, key: &str) -> Result<Option<Secret>> {
        let _g = self.lock.lock().map_err(|_| lock_poisoned())?;
        Ok(self.read()?.get(key).cloned())
    }
    fn set(&self, key: &str, value: &Secret) -> Result<()> {
        let _g = self.lock.lock().map_err(|_| lock_poisoned())?;
        let mut map = self.read()?;
        map.insert(key.to_owned(), value.clone());
        self.write(&map)
    }
    fn delete(&self, key: &str) -> Result<()> {
        let _g = self.lock.lock().map_err(|_| lock_poisoned())?;
        let mut map = self.read()?;
        if map.remove(key).is_some() {
            self.write(&map)?;
        }
        Ok(())
    }
    fn is_fallback(&self) -> bool {
        true
    }
}

/// The OS credential store via `keyring` (macOS Keychain, Windows Credential
/// Manager, Secret Service on Linux), service name `Lodestone`.
#[derive(Debug, Default)]
pub struct KeyringStore;

impl KeyringStore {
    /// Whether the platform credential store initialised.
    pub fn available() -> bool {
        keyring::Entry::store_status().is_ok()
    }

    fn entry(key: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(SECRET_SERVICE, key).map_err(keyring_error)
    }
}

/// Map keyring errors without ever formatting variants that carry secret bytes.
fn keyring_error(e: keyring::Error) -> Error {
    use keyring::Error as K;
    let what = match &e {
        K::PlatformFailure(err) => format!("platform failure: {err}"),
        K::NoStorageAccess(err) => format!("no storage access: {err}"),
        K::NoEntry => "no entry".to_owned(),
        K::BadEncoding(_) | K::BadDataFormat(..) => "stored value has a bad format".to_owned(),
        K::NoDefaultStore => "no credential store available".to_owned(),
        _ => "credential store error".to_owned(),
    };
    Error::other(format!("credential store: {what}"))
}

impl SecretStore for KeyringStore {
    fn get(&self, key: &str) -> Result<Option<Secret>> {
        match Self::entry(key)?.get_password() {
            Ok(v) => Ok(Some(Secret::new(v))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(keyring_error(e)),
        }
    }
    fn set(&self, key: &str, value: &Secret) -> Result<()> {
        Self::entry(key)?
            .set_password(value.expose())
            .map_err(keyring_error)
    }
    fn delete(&self, key: &str) -> Result<()> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keyring_error(e)),
        }
    }
    fn is_fallback(&self) -> bool {
        false
    }
}

/// The default store: the OS keychain when it initialises, else [`FileStore`].
/// Chosen lazily on first use so constructing it never touches the keychain.
pub struct AutoStore {
    file: PathBuf,
    chosen: OnceLock<Box<dyn SecretStore>>,
}

impl AutoStore {
    pub fn new(fallback_file: impl Into<PathBuf>) -> Self {
        Self {
            file: fallback_file.into(),
            chosen: OnceLock::new(),
        }
    }

    fn inner(&self) -> &dyn SecretStore {
        self.chosen
            .get_or_init(|| {
                if KeyringStore::available() {
                    Box::new(KeyringStore)
                } else {
                    tracing::warn!(
                        path = %self.file.display(),
                        "no OS credential store; keeping secrets in a 0600 file"
                    );
                    Box::new(FileStore::new(self.file.clone()))
                }
            })
            .as_ref()
    }
}

impl SecretStore for AutoStore {
    fn get(&self, key: &str) -> Result<Option<Secret>> {
        self.inner().get(key)
    }
    fn set(&self, key: &str, value: &Secret) -> Result<()> {
        self.inner().set(key, value)
    }
    fn delete(&self, key: &str) -> Result<()> {
        self.inner().delete(key)
    }
    fn is_fallback(&self) -> bool {
        self.inner().is_fallback()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(store: &dyn SecretStore) {
        assert_eq!(store.get("a").unwrap(), None);
        store.set("a", &Secret::new("one")).unwrap();
        store.set("b", &Secret::new("two")).unwrap();
        store.set("a", &Secret::new("three")).unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().expose(), "three");
        store.delete("a").unwrap();
        store.delete("a").unwrap();
        assert_eq!(store.get("a").unwrap(), None);
        assert_eq!(store.get("b").unwrap().unwrap().expose(), "two");
    }

    #[test]
    fn memory_store() {
        let s = MemoryStore::new();
        roundtrip(&s);
        assert!(!s.is_fallback());
    }

    #[test]
    fn file_store_roundtrip_and_perms() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("data/secrets.toml");
        let s = FileStore::new(&path);
        assert!(s.is_fallback());
        roundtrip(&s);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            // The data directory it created is owner-only too.
            let mode = std::fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // A fresh instance reads what the first wrote.
        assert_eq!(
            FileStore::new(&path).get("b").unwrap().unwrap().expose(),
            "two"
        );
    }

    /// A pre-existing world-readable file is replaced by an owner-only one, and no
    /// temp files are left behind.
    #[cfg(unix)]
    #[test]
    fn file_store_tightens_existing_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("secrets.toml");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        FileStore::new(&path).set("k", &Secret::new("v")).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("secrets.toml")]);
    }

    #[test]
    fn file_store_parse_error_does_not_leak() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("secrets.toml");
        std::fs::write(&path, "k = \"leaky-token\" junk").unwrap();
        let err = FileStore::new(&path).get("k").unwrap_err();
        assert!(!err.to_string().contains("leaky-token"));
    }
}
