//! Asset indexes (`assets/indexes/<id>.json`).

use std::collections::BTreeMap;

use lodestone_types::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIndex {
    pub objects: BTreeMap<String, AssetObject>,
    /// `pre-1.6`: copy objects into `<game_dir>/resources/<name>`.
    #[serde(default)]
    pub map_to_resources: bool,
    /// `legacy`: copy objects into `assets/virtual/<index id>/<name>`.
    #[serde(default, rename = "virtual")]
    pub r#virtual: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetObject {
    /// SHA-1 of the object; also its storage key.
    pub hash: String,
    pub size: u64,
}

impl AssetIndex {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(|e| Error::parse("asset index", e))
    }

    /// Sum of all object sizes, for progress reporting.
    pub fn total_size(&self) -> u64 {
        self.objects.values().map(|o| o.size).sum()
    }
}

impl AssetObject {
    /// Path under `assets/objects/`: `ab/abcdef...`.
    pub fn path(&self) -> String {
        let prefix = self.hash.get(..2).unwrap_or(&self.hash);
        format!("{prefix}/{}", self.hash)
    }

    /// Download URL on [`RESOURCES_URL`](crate::RESOURCES_URL).
    pub fn url(&self) -> String {
        format!("{}/{}", crate::RESOURCES_URL, self.path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_flags() {
        let idx = AssetIndex::parse(
            br#"{"virtual": true, "objects": {"sound/a.ogg": {"hash": "0123abcd", "size": 3}}}"#,
        )
        .unwrap();
        assert!(idx.r#virtual);
        assert!(!idx.map_to_resources);
        let idx = AssetIndex::parse(br#"{"map_to_resources": true, "objects": {}}"#).unwrap();
        assert!(idx.map_to_resources);
        assert!(!idx.r#virtual);
    }

    #[test]
    fn object_paths() {
        let o = AssetObject {
            hash: "b62ca8ec10d07e6bf5ac8dae0c8c1d2e6a1e3356".into(),
            size: 1,
        };
        assert_eq!(o.path(), "b6/b62ca8ec10d07e6bf5ac8dae0c8c1d2e6a1e3356");
        assert_eq!(
            o.url(),
            "https://resources.download.minecraft.net/b6/b62ca8ec10d07e6bf5ac8dae0c8c1d2e6a1e3356"
        );
    }
}
