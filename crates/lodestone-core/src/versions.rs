//! Minecraft versions from Mojang's manifest, for the version picker and `lodestone versions`.

use crate::Core;
use crate::services::CoreServices;
use crate::task::CoreTask;
use lodestone_meta::{VersionManifest, VersionType};
use lodestone_types::{Error, McVersion, Result};
use std::sync::Arc;
use std::time::Duration;

/// How old the cached manifest may be before it is refetched.
pub(crate) const MANIFEST_MAX_AGE: Duration = Duration::from_secs(60 * 60);

/// One entry of the version picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionSummary {
    pub id: McVersion,
    pub kind: VersionType,
    /// Release time, seconds since the Unix epoch.
    pub released: i64,
    /// `YYYY-MM-DD` (UTC).
    pub release_date: String,
}

impl VersionSummary {
    pub fn is_release(&self) -> bool {
        self.kind == VersionType::Release
    }
}

/// Every published version, newest first (the manifest's order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionList {
    pub latest_release: McVersion,
    pub latest_snapshot: McVersion,
    pub versions: Vec<VersionSummary>,
}

impl VersionList {
    fn from_manifest(manifest: VersionManifest) -> Self {
        let versions = manifest
            .versions
            .into_iter()
            .map(|v| {
                let date = v.release_time.date();
                VersionSummary {
                    id: v.id,
                    kind: v.kind,
                    released: v.release_time.unix_timestamp(),
                    release_date: format!(
                        "{:04}-{:02}-{:02}",
                        date.year(),
                        u8::from(date.month()),
                        date.day()
                    ),
                }
            })
            .collect();
        Self {
            latest_release: manifest.latest.release,
            latest_snapshot: manifest.latest.snapshot,
            versions,
        }
    }

    pub fn find(&self, id: &str) -> Option<&VersionSummary> {
        self.versions.iter().find(|v| v.id.as_str() == id)
    }
}

/// `core.versions()`.
#[derive(Clone)]
pub struct VersionsApi {
    services: Arc<CoreServices>,
}

impl Core {
    pub fn versions(&self) -> VersionsApi {
        VersionsApi {
            services: self.services().clone(),
        }
    }
}

/// The manifest: cached if younger than an hour (or whenever offline), else refetched,
/// falling back to a stale cache when the network fails.
pub(crate) async fn manifest(services: &CoreServices, max_age: Duration) -> Result<VersionList> {
    let versions = services.versions();
    let manifest = if services.offline {
        versions.cached_manifest().await.ok_or_else(|| {
            Error::NotFound("the version list (offline, and nothing is cached yet)".into())
        })?
    } else {
        versions.manifest(max_age).await?
    };
    Ok(VersionList::from_manifest(manifest))
}

impl VersionsApi {
    /// The version list (see [`manifest`] for caching).
    pub fn list(&self) -> CoreTask<VersionList> {
        let services = self.services.clone();
        self.services
            .task(async move { manifest(&services, MANIFEST_MAX_AGE).await })
    }

    /// The version list, refetched now unless offline.
    pub fn refresh(&self) -> CoreTask<VersionList> {
        let services = self.services.clone();
        self.services
            .task(async move { manifest(&services, Duration::ZERO).await })
    }
}
