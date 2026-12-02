//! `instance.toml` model.

use crate::settings::default_format;
use lodestone_types::{InstanceId, Loader, McVersion};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use time::OffsetDateTime;

/// File name of the per-instance config.
pub const INSTANCE_FILE: &str = "instance.toml";
/// Name of the game directory inside an instance.
pub const MINECRAFT_DIR: &str = ".minecraft";
/// File name of the instance's own icon.
pub const ICON_FILE: &str = "icon.png";
/// The `format` written by this version. Files with a higher format are refused rather
/// than rewritten, so an old launcher never downgrades a newer file.
pub const CURRENT_FORMAT: u32 = 1;

/// Window size for the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub fullscreen: bool,
}

impl Default for Resolution {
    fn default() -> Self {
        Self {
            width: 854,
            height: 480,
            fullscreen: false,
        }
    }
}

/// Per-instance launch settings; every field is an optional override of
/// [`GlobalSettings`](crate::GlobalSettings). Unset fields are omitted from the file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InstanceSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_min_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_max_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jvm_args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<Resolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapper_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_launch_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_exit_hook: Option<String>,
    /// Keys this version does not know (written by a newer Lodestone); kept on rewrite.
    #[serde(flatten)]
    pub extra: toml::Table,
}

/// The contents of `instance.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstanceConfig {
    /// Schema version for migrations.
    #[serde(default = "default_format")]
    pub format: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// `"icon.png"` (a file in the instance dir) or `"builtin:<name>"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub game_version: McVersion,
    pub loader: Loader,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader_version: Option<String>,
    #[serde(with = "toml_datetime")]
    pub created: OffsetDateTime,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "toml_datetime::option"
    )]
    pub last_played: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "settings_is_empty")]
    pub settings: InstanceSettings,
    /// Top-level keys this version does not know; kept on rewrite.
    #[serde(flatten)]
    pub extra: toml::Table,
}

/// (De)serialize an [`OffsetDateTime`] as a native TOML datetime
/// (`created = 2026-12-02T14:44:58Z`). A quoted RFC 3339 string is accepted when reading,
/// so a hand-edited file works either way.
mod toml_datetime {
    use serde::de::{self, MapAccess, Visitor};
    use serde::{Deserializer, Serializer};
    use std::fmt;
    use time::OffsetDateTime;
    use time::format_description::well_known::Rfc3339;

    pub fn serialize<S: Serializer>(t: &OffsetDateTime, s: S) -> Result<S::Ok, S::Error> {
        let text = t.format(&Rfc3339).map_err(serde::ser::Error::custom)?;
        let dt: toml::value::Datetime = text.parse().map_err(serde::ser::Error::custom)?;
        serde::Serialize::serialize(&dt, s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<OffsetDateTime, D::Error> {
        d.deserialize_any(DateVisitor)
    }

    struct DateVisitor;

    fn parse<E: de::Error>(text: &str) -> Result<OffsetDateTime, E> {
        OffsetDateTime::parse(text, &Rfc3339).map_err(|e| {
            E::custom(format!(
                "invalid date-time `{text}` (need an offset, like 2026-12-02T14:44:58Z): {e}"
            ))
        })
    }

    impl<'de> Visitor<'de> for DateVisitor {
        type Value = OffsetDateTime;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a TOML date-time or an RFC 3339 string")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            parse(v)
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            let dt = <toml::value::Datetime as serde::Deserialize>::deserialize(
                de::value::MapAccessDeserializer::new(map),
            )?;
            parse(&dt.to_string())
        }
    }

    pub mod option {
        use super::*;

        pub fn serialize<S: Serializer>(
            t: &Option<OffsetDateTime>,
            s: S,
        ) -> Result<S::Ok, S::Error> {
            match t {
                Some(t) => super::serialize(t, s),
                None => s.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            d: D,
        ) -> Result<Option<OffsetDateTime>, D::Error> {
            struct OptVisitor;
            impl<'de> Visitor<'de> for OptVisitor {
                type Value = Option<OffsetDateTime>;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("an optional TOML date-time")
                }
                fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                    Ok(None)
                }
                fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                    Ok(None)
                }
                fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    super::deserialize(d).map(Some)
                }
            }
            d.deserialize_option(OptVisitor)
        }
    }
}

fn settings_is_empty(s: &InstanceSettings) -> bool {
    *s == InstanceSettings::default()
}

/// A loaded instance: its id (directory name), directory and config.
#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    pub id: InstanceId,
    pub dir: PathBuf,
    pub config: InstanceConfig,
}

impl Instance {
    /// The game directory (`--gameDir`).
    pub fn minecraft_dir(&self) -> PathBuf {
        self.dir.join(MINECRAFT_DIR)
    }

    /// The icon file, when the instance uses its own image (not a `builtin:` icon).
    /// Does not touch the disk; the file may be missing.
    pub fn icon_path(&self) -> Option<PathBuf> {
        let name = self.config.icon.as_deref()?;
        let plain = !name.is_empty()
            && !name.starts_with("builtin:")
            && !name.contains(['/', '\\'])
            && name != "."
            && name != "..";
        plain.then(|| self.dir.join(name))
    }
}

/// Input to [`InstanceManager::create`](crate::InstanceManager::create).
#[derive(Debug, Clone)]
pub struct NewInstance {
    pub name: String,
    pub group: Option<String>,
    pub game_version: McVersion,
    pub loader: Loader,
    pub loader_version: Option<String>,
    /// Image to use as the icon (copied and shrunk to ≤ 256 px).
    pub icon: Option<PathBuf>,
}
