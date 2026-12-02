//! Strongly typed identifiers.

use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

string_id!(
    /// Instance identifier; also the directory name under `instances/`.
    /// Filesystem-safe slug (`[a-z0-9-_.]`), unique per data dir.
    InstanceId
);
string_id!(
    /// Account identifier (Minecraft profile UUID without dashes, or `dev-offline`).
    AccountId
);
string_id!(
    /// A content project identifier, scoped to its [`crate::ContentSource`].
    ProjectId
);
string_id!(
    /// A content version (file release) identifier, scoped to its source.
    VersionId
);
string_id!(
    /// A Minecraft version id exactly as Mojang's manifest spells it
    /// (`1.20.1`, `24w14a`, `26.1`). Never parse it for semantics —
    /// use the version JSON instead.
    McVersion
);

/// Identifier of a background job in the core job registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(pub u64);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "job-{}", self.0)
    }
}
