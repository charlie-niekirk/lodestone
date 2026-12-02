//! File hashes as reported by Mojang, Modrinth and CurseForge.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum HashAlgo {
    Sha1,
    Sha256,
    Sha512,
    /// CurseForge fingerprint (MurmurHash2 over the file with whitespace stripped).
    Murmur2,
}

/// Known hashes of one file. Hex strings are lowercase.
/// At least one hash should be present for anything we download.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Hashes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub murmur2: Option<u32>,
}

impl Hashes {
    pub fn sha1(hex: impl Into<String>) -> Self {
        Self {
            sha1: Some(hex.into().to_ascii_lowercase()),
            ..Self::default()
        }
    }

    pub fn sha512(hex: impl Into<String>) -> Self {
        Self {
            sha512: Some(hex.into().to_ascii_lowercase()),
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.sha1.is_none()
            && self.sha256.is_none()
            && self.sha512.is_none()
            && self.murmur2.is_none()
    }

    /// The strongest cryptographic hash available, for verification and
    /// content-addressed storage. Murmur2 is never "strongest".
    pub fn strongest(&self) -> Option<(HashAlgo, &str)> {
        self.sha512
            .as_deref()
            .map(|h| (HashAlgo::Sha512, h))
            .or_else(|| self.sha256.as_deref().map(|h| (HashAlgo::Sha256, h)))
            .or_else(|| self.sha1.as_deref().map(|h| (HashAlgo::Sha1, h)))
    }

    /// True if every hash present in both sides agrees and at least one overlaps.
    pub fn matches(&self, other: &Hashes) -> bool {
        let mut overlap = false;
        macro_rules! cmp {
            ($f:ident) => {
                if let (Some(a), Some(b)) = (&self.$f, &other.$f) {
                    if a != b {
                        return false;
                    }
                    overlap = true;
                }
            };
        }
        cmp!(sha1);
        cmp!(sha256);
        cmp!(sha512);
        cmp!(murmur2);
        overlap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strongest_prefers_sha512() {
        let h = Hashes {
            sha1: Some("aa".into()),
            sha512: Some("bb".into()),
            ..Default::default()
        };
        assert_eq!(h.strongest(), Some((HashAlgo::Sha512, "bb")));
    }

    #[test]
    fn matches_requires_overlap_and_agreement() {
        let a = Hashes::sha1("AB");
        assert!(a.matches(&Hashes::sha1("ab")));
        assert!(!a.matches(&Hashes::sha1("cd")));
        assert!(!a.matches(&Hashes::sha512("ab")));
    }
}
