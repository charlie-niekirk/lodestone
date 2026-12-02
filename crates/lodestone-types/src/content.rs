//! Content (mods, packs, shaders...) and the provider trait every source implements.

use crate::{Hashes, Loader, McVersion, ProjectId, Result, VersionId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use time::OffsetDateTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContentKind {
    Mod,
    ResourcePack,
    ShaderPack,
    DataPack,
    Modpack,
    World,
}

impl ContentKind {
    /// Directory under `.minecraft/` where this kind is installed
    /// (data packs live per world and return `None`).
    pub const fn install_dir(self) -> Option<&'static str> {
        match self {
            ContentKind::Mod => Some("mods"),
            ContentKind::ResourcePack => Some("resourcepacks"),
            ContentKind::ShaderPack => Some("shaderpacks"),
            ContentKind::World => Some("saves"),
            ContentKind::DataPack | ContentKind::Modpack => None,
        }
    }
}

/// Where a piece of content came from. Recorded in `lodestone.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContentSource {
    Modrinth,
    CurseForge,
    GitHub,
    Url,
    /// Added by the user from disk; no remote provenance.
    Local,
}

impl ContentSource {
    pub const fn name(self) -> &'static str {
        match self {
            ContentSource::Modrinth => "Modrinth",
            ContentSource::CurseForge => "CurseForge",
            ContentSource::GitHub => "GitHub",
            ContentSource::Url => "URL",
            ContentSource::Local => "Local",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SearchSort {
    #[default]
    Relevance,
    Downloads,
    Follows,
    Newest,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SearchQuery {
    pub text: String,
    pub kind: Option<ContentKind>,
    pub game_version: Option<McVersion>,
    pub loader: Option<Loader>,
    /// Provider-specific category slugs.
    pub categories: Vec<String>,
    pub sort: SearchSort,
    pub offset: u32,
    /// Page size; providers clamp to their own maximum.
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub source: ContentSource,
    pub id: ProjectId,
    pub slug: Option<String>,
    pub kind: ContentKind,
    pub title: String,
    pub description: String,
    pub author: String,
    pub icon_url: Option<String>,
    pub downloads: u64,
    pub follows: u64,
    pub categories: Vec<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub updated: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchPage {
    pub hits: Vec<ProjectSummary>,
    pub offset: u32,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub summary: ProjectSummary,
    /// Long description, Markdown (or HTML for CurseForge; see `body_is_html`).
    pub body: String,
    pub body_is_html: bool,
    pub gallery: Vec<String>,
    pub links: HashMap<String, String>,
    pub license: Option<String>,
    pub game_versions: Vec<McVersion>,
    pub loaders: Vec<Loader>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DependencyKind {
    Required,
    Optional,
    Incompatible,
    Embedded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    pub project: Option<ProjectId>,
    pub version: Option<VersionId>,
    /// Some sources only give a file name for dependencies.
    pub file_name: Option<String>,
    pub kind: DependencyKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentFile {
    /// `None` when the source forbids third-party downloads (CurseForge opt-out).
    pub url: Option<String>,
    pub file_name: String,
    pub size: u64,
    pub hashes: Hashes,
    pub primary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    Release,
    Beta,
    Alpha,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentVersion {
    pub source: ContentSource,
    pub id: VersionId,
    pub project: ProjectId,
    pub name: String,
    pub version_number: String,
    pub channel: ReleaseChannel,
    pub game_versions: Vec<McVersion>,
    pub loaders: Vec<Loader>,
    pub files: Vec<ContentFile>,
    pub dependencies: Vec<Dependency>,
    #[serde(with = "time::serde::rfc3339")]
    pub published: OffsetDateTime,
    pub changelog: Option<String>,
}

impl ContentVersion {
    pub fn primary_file(&self) -> Option<&ContentFile> {
        self.files
            .iter()
            .find(|f| f.primary)
            .or_else(|| self.files.first())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VersionFilter {
    pub game_versions: Vec<McVersion>,
    pub loaders: Vec<Loader>,
    /// Include beta/alpha releases.
    pub include_prerelease: bool,
}

/// A content source: Modrinth, CurseForge, GitHub releases, direct URL.
/// Implementations live in `lodestone-content` and are registered with the core.
#[async_trait::async_trait]
pub trait ContentProvider: Send + Sync {
    fn source(&self) -> ContentSource;

    async fn search(&self, query: &SearchQuery) -> Result<SearchPage>;

    async fn project(&self, id: &ProjectId) -> Result<Project>;

    /// Versions of a project, newest first, filtered.
    async fn versions(
        &self,
        project: &ProjectId,
        filter: &VersionFilter,
    ) -> Result<Vec<ContentVersion>>;

    async fn version(&self, id: &VersionId) -> Result<ContentVersion>;

    /// Identify local files by hash. Keys of the result are indices into `files`.
    /// Providers that cannot look up by hash return an empty map.
    async fn identify(&self, files: &[Hashes]) -> Result<HashMap<usize, ContentVersion>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_dirs() {
        assert_eq!(ContentKind::Mod.install_dir(), Some("mods"));
        assert_eq!(ContentKind::DataPack.install_dir(), None);
    }

    #[test]
    fn primary_file_falls_back_to_first() {
        let file = |primary| ContentFile {
            url: None,
            file_name: format!("{primary}.jar"),
            size: 1,
            hashes: Hashes::default(),
            primary,
        };
        let v = ContentVersion {
            source: ContentSource::Modrinth,
            id: "v".into(),
            project: "p".into(),
            name: "n".into(),
            version_number: "1".into(),
            channel: ReleaseChannel::Release,
            game_versions: vec![],
            loaders: vec![],
            files: vec![file(false), file(false)],
            dependencies: vec![],
            published: OffsetDateTime::UNIX_EPOCH,
            changelog: None,
        };
        assert_eq!(v.primary_file().unwrap().file_name, "false.jar");
    }
}
