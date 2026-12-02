//! `version_manifest_v2.json`: the list of every published Minecraft version.

use std::fmt;

use lodestone_types::{Error, McVersion, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::OffsetDateTime;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionManifest {
    pub latest: Latest,
    pub versions: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Latest {
    pub release: McVersion,
    pub snapshot: McVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub id: McVersion,
    #[serde(rename = "type")]
    pub kind: VersionType,
    /// URL of this version's JSON.
    pub url: String,
    /// SHA-1 of the version JSON (absent from the v1 manifest, then empty).
    #[serde(default)]
    pub sha1: String,
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub release_time: OffsetDateTime,
    /// 0 for versions without the modern safety features, 1 for newer ones.
    #[serde(default)]
    pub compliance_level: u32,
}

/// The manifest's `type` field. Unknown values are kept verbatim in [`VersionType::Other`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum VersionType {
    Release,
    Snapshot,
    OldBeta,
    OldAlpha,
    Other(String),
}

impl VersionManifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(|e| Error::parse("version manifest", e))
    }

    pub fn find(&self, id: &str) -> Option<&ManifestEntry> {
        self.versions.iter().find(|v| v.id.as_str() == id)
    }

    pub fn latest_release(&self) -> Option<&ManifestEntry> {
        self.find(self.latest.release.as_str())
    }

    pub fn latest_snapshot(&self) -> Option<&ManifestEntry> {
        self.find(self.latest.snapshot.as_str())
    }
}

impl VersionType {
    pub fn as_str(&self) -> &str {
        match self {
            VersionType::Release => "release",
            VersionType::Snapshot => "snapshot",
            VersionType::OldBeta => "old_beta",
            VersionType::OldAlpha => "old_alpha",
            VersionType::Other(s) => s,
        }
    }
}

impl From<&str> for VersionType {
    fn from(s: &str) -> Self {
        match s {
            "release" => VersionType::Release,
            "snapshot" => VersionType::Snapshot,
            "old_beta" => VersionType::OldBeta,
            "old_alpha" => VersionType::OldAlpha,
            other => VersionType::Other(other.to_owned()),
        }
    }
}

impl fmt::Display for VersionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for VersionType {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for VersionType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(VersionType::from(s.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_type_round_trip() {
        for s in ["release", "snapshot", "old_beta", "old_alpha", "pending"] {
            let t: VersionType = serde_json::from_str(&format!("\"{s}\"")).unwrap();
            assert_eq!(t.as_str(), s);
            assert_eq!(serde_json::to_string(&t).unwrap(), format!("\"{s}\""));
        }
        assert_eq!(
            VersionType::from("pending"),
            VersionType::Other("pending".into())
        );
    }
}
