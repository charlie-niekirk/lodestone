//! Where Lodestone keeps its files.

use lodestone_types::{Error, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Environment variable that overrides the data directory (tests, portable installs).
pub const DATA_DIR_ENV: &str = "LODESTONE_DATA_DIR";

/// File in the platform default data directory that points at the data directory the user
/// chose during onboarding (one line: an absolute path). Absent for the default location.
pub const LOCATION_POINTER_FILE: &str = "location";

/// Every path Lodestone owns, derived from one root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    pub root: PathBuf,
}

impl DataDirs {
    /// `LODESTONE_DATA_DIR` if set (and non-empty), else the platform default:
    /// macOS `~/Library/Application Support/Lodestone`, Linux
    /// `$XDG_DATA_HOME/lodestone` (fallback `~/.local/share/lodestone`).
    ///
    /// Without the override, the location the user chose in onboarding wins over the platform
    /// default (see [`LOCATION_POINTER_FILE`]).
    pub fn resolve() -> Result<Self> {
        let override_dir = std::env::var_os(DATA_DIR_ENV).filter(|d| !d.is_empty());
        if override_dir.is_some() {
            return Self::resolve_with(override_dir);
        }
        Ok(Self::follow_pointer(Self::resolve_with(None)?))
    }

    /// `default`, or the folder its [`LOCATION_POINTER_FILE`] names. A pointer to a folder that
    /// is gone (an unplugged drive, say) is ignored with a warning, so the launcher still starts
    /// on the default location; the folder is never created here.
    pub fn follow_pointer(default: Self) -> Self {
        match Self::read_location_pointer(&default.root) {
            Some(chosen) if chosen.is_dir() => Self::at(chosen),
            Some(chosen) => {
                tracing::warn!(
                    chosen = %chosen.display(),
                    default = %default.root.display(),
                    "the chosen data folder is missing; using the default location"
                );
                default
            }
            None => default,
        }
    }

    /// The directory the pointer file in `default_root` names, if it holds an absolute path.
    pub fn read_location_pointer(default_root: &Path) -> Option<PathBuf> {
        let text = std::fs::read_to_string(default_root.join(LOCATION_POINTER_FILE)).ok()?;
        let path = PathBuf::from(text.lines().next()?.trim());
        path.is_absolute().then_some(path)
    }

    /// Point future launches at `chosen` (an absolute path) by writing the pointer file into
    /// `default_root`. Choosing `default_root` itself removes the pointer.
    pub fn write_location_pointer(default_root: &Path, chosen: &Path) -> Result<()> {
        let file = default_root.join(LOCATION_POINTER_FILE);
        if chosen == default_root {
            return match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::io(&file, e)),
                _ => Ok(()),
            };
        }
        std::fs::create_dir_all(default_root).map_err(|e| Error::io(default_root, e))?;
        crate::atomic_write(&file, format!("{}\n", chosen.display()).as_bytes())
    }

    /// [`resolve`](Self::resolve) with the override passed explicitly.
    pub fn resolve_with(override_dir: Option<OsString>) -> Result<Self> {
        if let Some(dir) = override_dir.filter(|d| !d.is_empty()) {
            return Ok(Self::at(PathBuf::from(dir)));
        }
        let project = directories::ProjectDirs::from("", "", "Lodestone")
            .ok_or_else(|| Error::other("could not determine the user's data directory"))?;
        Ok(Self::at(project.data_dir()))
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Create every directory in the layout. Idempotent.
    pub fn ensure(&self) -> Result<()> {
        let assets = self.assets();
        let dirs = [
            self.versions(),
            self.libraries(),
            assets.join("indexes"),
            assets.join("objects"),
            assets.join("log_configs"),
            self.java(),
            self.store(),
            self.instances(),
            self.cache(),
            self.thumbnails(),
            self.logs(),
        ];
        for dir in dirs {
            std::fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
        }
        Ok(())
    }

    pub fn versions(&self) -> PathBuf {
        self.root.join("versions")
    }
    pub fn libraries(&self) -> PathBuf {
        self.root.join("libraries")
    }
    pub fn assets(&self) -> PathBuf {
        self.root.join("assets")
    }
    pub fn java(&self) -> PathBuf {
        self.root.join("java")
    }
    /// Content-addressed store (see [`ContentStore`](crate::ContentStore)).
    pub fn store(&self) -> PathBuf {
        self.root.join("store")
    }
    pub fn instances(&self) -> PathBuf {
        self.root.join("instances")
    }
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn thumbnails(&self) -> PathBuf {
        self.cache().join("thumbnails")
    }
    /// Launcher logs (not instance logs).
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn database(&self) -> PathBuf {
        self.root.join("lodestone.db")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_wins_and_empty_is_ignored() {
        let d = DataDirs::resolve_with(Some("/tmp/x".into())).unwrap();
        assert_eq!(d.root, PathBuf::from("/tmp/x"));
        let d = DataDirs::resolve_with(Some("".into())).unwrap();
        assert!(d.root.ends_with("Lodestone") || d.root.ends_with("lodestone"));
    }

    #[test]
    fn location_pointer_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let default = tmp.path().join("default");
        let chosen = tmp.path().join("elsewhere");
        assert_eq!(DataDirs::read_location_pointer(&default), None);
        DataDirs::write_location_pointer(&default, &chosen).unwrap();
        assert_eq!(DataDirs::read_location_pointer(&default), Some(chosen));
        // Choosing the default again removes the pointer; doing it twice is fine.
        DataDirs::write_location_pointer(&default, &default).unwrap();
        DataDirs::write_location_pointer(&default, &default).unwrap();
        assert_eq!(DataDirs::read_location_pointer(&default), None);
        // Relative paths are ignored.
        std::fs::create_dir_all(&default).unwrap();
        std::fs::write(default.join(LOCATION_POINTER_FILE), "relative/dir\n").unwrap();
        assert_eq!(DataDirs::read_location_pointer(&default), None);
    }

    #[test]
    fn a_missing_pointer_target_falls_back_to_the_default_without_creating_it() {
        let tmp = tempfile::tempdir().unwrap();
        let default = tmp.path().join("default");
        let chosen = tmp.path().join("unplugged-drive");
        DataDirs::write_location_pointer(&default, &chosen).unwrap();

        let dirs = DataDirs::follow_pointer(DataDirs::at(&default));
        assert_eq!(dirs.root, default);
        assert!(!chosen.exists(), "the missing folder is not created");

        // Once the folder exists again, the pointer applies.
        std::fs::create_dir_all(&chosen).unwrap();
        assert_eq!(
            DataDirs::follow_pointer(DataDirs::at(&default)).root,
            chosen
        );
    }

    #[test]
    fn layout_and_ensure() {
        let tmp = tempfile::tempdir().unwrap();
        let d = DataDirs::at(tmp.path().join("data"));
        d.ensure().unwrap();
        d.ensure().unwrap();
        for p in [
            d.versions(),
            d.libraries(),
            d.assets().join("indexes"),
            d.assets().join("objects"),
            d.assets().join("log_configs"),
            d.java(),
            d.store(),
            d.instances(),
            d.cache(),
            d.thumbnails(),
            d.logs(),
        ] {
            assert!(p.is_dir(), "{p:?}");
            assert!(p.starts_with(&d.root));
        }
        assert_eq!(d.database(), d.root.join("lodestone.db"));
    }
}
