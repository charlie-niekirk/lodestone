//! Where Lodestone keeps its files.

use lodestone_types::{Error, Result};
use std::ffi::OsString;
use std::path::PathBuf;

/// Environment variable that overrides the data directory (tests, portable installs).
pub const DATA_DIR_ENV: &str = "LODESTONE_DATA_DIR";

/// Every path Lodestone owns, derived from one root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs {
    pub root: PathBuf,
}

impl DataDirs {
    /// `LODESTONE_DATA_DIR` if set (and non-empty), else the platform default:
    /// macOS `~/Library/Application Support/Lodestone`, Linux
    /// `$XDG_DATA_HOME/lodestone` (fallback `~/.local/share/lodestone`).
    pub fn resolve() -> Result<Self> {
        Self::resolve_with(std::env::var_os(DATA_DIR_ENV))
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
