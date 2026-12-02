//! Mod loaders and the installer trait each loader implements.

use crate::{Error, McVersion, ProgressSink, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Loader {
    Vanilla,
    Fabric,
    Quilt,
    #[serde(rename = "neoforge")]
    NeoForge,
    Forge,
}

impl Loader {
    pub const ALL: [Loader; 5] = [
        Loader::Vanilla,
        Loader::Fabric,
        Loader::Quilt,
        Loader::NeoForge,
        Loader::Forge,
    ];

    /// Display name.
    pub const fn name(self) -> &'static str {
        match self {
            Loader::Vanilla => "Vanilla",
            Loader::Fabric => "Fabric",
            Loader::Quilt => "Quilt",
            Loader::NeoForge => "NeoForge",
            Loader::Forge => "Forge",
        }
    }

    /// Identifier as used by Modrinth's `loaders` facet and our TOML files.
    pub const fn slug(self) -> &'static str {
        match self {
            Loader::Vanilla => "vanilla",
            Loader::Fabric => "fabric",
            Loader::Quilt => "quilt",
            Loader::NeoForge => "neoforge",
            Loader::Forge => "forge",
        }
    }

    pub fn from_slug(slug: &str) -> Result<Self> {
        Loader::ALL
            .into_iter()
            .find(|l| l.slug().eq_ignore_ascii_case(slug))
            .ok_or_else(|| Error::Unsupported(format!("unknown loader `{slug}`")))
    }

    /// Quilt can load most Fabric mods.
    pub fn accepts_mods_for(self, other: Loader) -> bool {
        self == other || (self == Loader::Quilt && other == Loader::Fabric)
    }
}

impl std::fmt::Display for Loader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// One installable loader version for a given game version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoaderVersionInfo {
    pub loader: Loader,
    /// Loader version string as the upstream spells it (`0.16.9`, `21.1.77`, `47.3.0`).
    pub version: String,
    pub game_version: McVersion,
    pub stable: bool,
    /// Upstream marks this as recommended (Forge "recommended", Fabric/Quilt latest stable).
    pub recommended: bool,
}

/// Everything an installer needs, as plain paths. Installers own their own
/// HTTP client (constructed with `lodestone-net`), so this stays I/O-free.
#[derive(Debug, Clone)]
pub struct LoaderInstallRequest {
    pub game_version: McVersion,
    pub loader_version: String,
    /// Shared `versions/` directory; the installer writes `<id>/<id>.json` here.
    pub versions_dir: PathBuf,
    /// Shared `libraries/` directory (Maven layout).
    pub libraries_dir: PathBuf,
    /// Java executable for installers that run processors (Forge/NeoForge).
    pub java: Option<PathBuf>,
    /// Scratch directory the installer may use and should clean up.
    pub temp_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoaderInstallOutcome {
    /// The version id written under `versions/` (e.g. `fabric-loader-0.16.9-1.21.1`).
    /// Its JSON may use `inheritsFrom` to point at the vanilla version.
    pub version_id: String,
}

/// Implemented once per loader in `lodestone-loaders`.
#[async_trait::async_trait]
pub trait LoaderInstaller: Send + Sync {
    fn loader(&self) -> Loader;

    /// Available loader versions for `game_version`, newest first.
    async fn versions(&self, game_version: &McVersion) -> Result<Vec<LoaderVersionInfo>>;

    /// Install the loader. Idempotent: re-running with the same request is a no-op
    /// once files are present and verified.
    async fn install(
        &self,
        request: &LoaderInstallRequest,
        progress: &ProgressSink,
    ) -> Result<LoaderInstallOutcome>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_roundtrip() {
        for l in Loader::ALL {
            assert_eq!(Loader::from_slug(l.slug()).unwrap(), l);
            let json = serde_json::to_string(&l).unwrap();
            assert_eq!(json, format!("\"{}\"", l.slug()));
        }
        assert!(Loader::from_slug("rift").is_err());
    }

    #[test]
    fn quilt_accepts_fabric() {
        assert!(Loader::Quilt.accepts_mods_for(Loader::Fabric));
        assert!(!Loader::Fabric.accepts_mods_for(Loader::Quilt));
    }
}
