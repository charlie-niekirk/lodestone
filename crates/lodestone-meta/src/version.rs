//! The version JSON (`versions/<id>/<id>.json`) used by Mojang, Fabric, Quilt, Forge and
//! NeoForge, plus `inheritsFrom` merging.

use std::collections::{BTreeMap, HashSet};

use lodestone_types::{Error, McVersion, Result};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::arguments::ArgumentsSection;
use crate::library::Library;
use crate::manifest::VersionType;
use crate::time_serde::lenient_option;

/// A version JSON. Every field is optional where loader profiles may omit it; unknown fields
/// are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionJson {
    pub id: McVersion,
    /// Parent version for loader profiles. Cleared (or advanced up the chain) by
    /// [`VersionJson::merge_inherits`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherits_from: Option<McVersion>,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<VersionType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_class: Option<String>,
    /// Legacy (pre-1.13) game arguments as one space-separated template string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minecraft_arguments: Option<String>,
    /// Modern (1.13+) arguments; loader profiles may carry them on top of a legacy parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<ArgumentsSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_index: Option<AssetIndexRef>,
    /// Asset index id (`legacy`, `pre-1.6`, `1.16`, `29`...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets: Option<String>,
    /// `client`, `client_mappings`, `server`, `server_mappings`, `windows_server`...
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub downloads: BTreeMap<String, Download>,
    #[serde(default)]
    pub libraries: Vec<Library>,
    /// `client` → log4j configuration.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub logging: BTreeMap<String, LoggingConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_version: Option<JavaVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compliance_level: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum_launcher_version: Option<u32>,
    #[serde(
        default,
        with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub release_time: Option<OffsetDateTime>,
    #[serde(
        default,
        with = "lenient_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub time: Option<OffsetDateTime>,
    /// Which version's client jar to run (legacy Forge sets it; [`merge_inherits`] sets it to
    /// the parent's id). See [`VersionJson::client_jar_id`].
    ///
    /// [`merge_inherits`]: VersionJson::merge_inherits
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jar: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetIndexRef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggingConfig {
    /// JVM argument template, e.g. `-Dlog4j.configurationFile=${path}`.
    pub argument: String,
    pub file: LoggingFile,
    /// `log4j2-xml`.
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggingFile {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JavaVersion {
    /// Mojang runtime component (`jre-legacy`, `java-runtime-delta`...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    pub major_version: u32,
}

/// Which Java a version needs. Consumed by `lodestone-java`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JavaRequirement {
    pub major: u32,
    /// Mojang runtime component, when the version names one.
    pub component: Option<String>,
}

impl Default for JavaRequirement {
    /// Versions without `javaVersion` predate it and run on Java 8.
    fn default() -> Self {
        Self {
            major: 8,
            component: None,
        }
    }
}

impl VersionJson {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(|e| Error::parse("version JSON", e))
    }

    /// Merges this child (loader profile) over `parent` (usually vanilla):
    ///
    /// * libraries: the child's first, then the parent's minus any whose
    ///   [`Library::dedupe_key`] the child already provides (child wins). Duplicates *within*
    ///   one side are kept. A parent entry with a legacy `natives` map is only replaced by a
    ///   child natives-map entry; if the child replaces just the plain jar, the parent entry
    ///   stays for its natives but loses its classpath jar;
    /// * `arguments.game` / `jvm`: parent's, then the child's. A legacy parent's
    ///   `minecraftArguments` is kept unless the child sets its own;
    /// * `mainClass`, `javaVersion`, `type`, `assets`, `assetIndex`, `logging`, times:
    ///   the child's when present, otherwise the parent's; `downloads` merge per key;
    /// * `inheritsFrom` becomes the parent's (normally `None`), so chains can be merged one
    ///   step at a time; `jar` falls back to the root parent's id.
    #[must_use]
    pub fn merge_inherits(self, parent: VersionJson) -> VersionJson {
        let child = self;

        let child_keys: HashSet<String> = child.libraries.iter().map(Library::dedupe_key).collect();
        let mut libraries = child.libraries;
        for mut lib in parent.libraries {
            if child_keys.contains(&lib.dedupe_key()) {
                continue;
            }
            // A parent natives-map entry survives a child that replaces only the plain jar, but
            // in its natives role alone: its own classpath jar is the version the child replaced.
            if !lib.natives.is_empty()
                && child_keys.contains(&lib.artifact_key())
                && let Some(d) = lib.downloads.as_mut()
            {
                d.artifact = None;
            }
            libraries.push(lib);
        }

        let arguments = match (parent.arguments, child.arguments) {
            (None, c) => c,
            (p, None) => p,
            (Some(mut p), Some(c)) => {
                p.game.extend(c.game);
                p.jvm.extend(c.jvm);
                p.default_user_jvm.extend(c.default_user_jvm);
                Some(p)
            }
        };

        let mut downloads = parent.downloads;
        downloads.extend(child.downloads);

        let logging = if child.logging.is_empty() {
            parent.logging
        } else {
            child.logging
        };

        // The game jar belongs to the root of the chain, so only default it once the parent
        // has no parent of its own.
        let jar = child
            .jar
            .or(parent.jar)
            .or_else(|| parent.inherits_from.is_none().then(|| parent.id.0.clone()));

        VersionJson {
            id: child.id,
            inherits_from: parent.inherits_from,
            kind: child.kind.or(parent.kind),
            main_class: child.main_class.or(parent.main_class),
            minecraft_arguments: child.minecraft_arguments.or(parent.minecraft_arguments),
            arguments,
            asset_index: child.asset_index.or(parent.asset_index),
            assets: child.assets.or(parent.assets),
            downloads,
            libraries,
            logging,
            java_version: child.java_version.or(parent.java_version),
            compliance_level: child.compliance_level.or(parent.compliance_level),
            minimum_launcher_version: child
                .minimum_launcher_version
                .or(parent.minimum_launcher_version),
            release_time: child.release_time.or(parent.release_time),
            time: child.time.or(parent.time),
            jar,
        }
    }

    /// Java major version and runtime component; Java 8 with no component when absent.
    pub fn java_requirement(&self) -> JavaRequirement {
        match &self.java_version {
            Some(j) => JavaRequirement {
                major: j.major_version,
                component: j.component.clone(),
            },
            None => JavaRequirement::default(),
        }
    }

    /// Id of the version whose `<id>.jar` is the game jar: `jar` if set, else this id.
    pub fn client_jar_id(&self) -> &str {
        self.jar.as_deref().unwrap_or(self.id.as_str())
    }

    /// The `client` download (the game jar), if this JSON (or its merged parent) has one.
    pub fn client_download(&self) -> Option<&Download> {
        self.downloads.get("client")
    }

    /// Whether this version uses the legacy `minecraftArguments` template.
    pub fn is_legacy_arguments(&self) -> bool {
        self.minecraft_arguments.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v(value: serde_json::Value) -> VersionJson {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn unknown_fields_and_shapes_parse() {
        let parsed = v(json!({
            "id": "x",
            "somethingNew": {"a": 1},
            "arguments": { "game": ["--a", {"weird": true}], "jvm": [], "future-key": [] },
            "libraries": [{ "name": "a:b:1", "newField": 3 }]
        }));
        assert_eq!(parsed.libraries.len(), 1);
        assert_eq!(parsed.java_requirement(), JavaRequirement::default());
    }

    #[test]
    fn merge_child_library_wins_and_parent_duplicates_survive() {
        let parent = v(json!({
            "id": "1.0",
            "mainClass": "net.minecraft.client.main.Main",
            "javaVersion": { "component": "java-runtime-gamma", "majorVersion": 17 },
            "downloads": { "client": { "url": "c", "sha1": "s", "size": 1 } },
            "libraries": [
                { "name": "org.ow2.asm:asm:9.3" },
                { "name": "org.lwjgl:lwjgl:3.2.2" },
                { "name": "org.lwjgl:lwjgl:3.2.2", "natives": { "linux": "natives-linux" } },
                { "name": "org.lwjgl:lwjgl:3.3.1:natives-linux" }
            ],
            "arguments": { "game": ["--p"], "jvm": ["-Dp"] }
        }));
        let child = v(json!({
            "id": "loader-1.0",
            "inheritsFrom": "1.0",
            "mainClass": "loader.Main",
            "libraries": [{ "name": "org.ow2.asm:asm:9.8" }],
            "arguments": { "game": ["--c"], "jvm": ["-Dc"] }
        }));
        let m = child.merge_inherits(parent);
        let names: Vec<&str> = m.libraries.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "org.ow2.asm:asm:9.8",
                "org.lwjgl:lwjgl:3.2.2",
                "org.lwjgl:lwjgl:3.2.2",
                "org.lwjgl:lwjgl:3.3.1:natives-linux"
            ]
        );
        assert_eq!(m.id.as_str(), "loader-1.0");
        assert_eq!(m.inherits_from, None);
        assert_eq!(m.main_class.as_deref(), Some("loader.Main"));
        assert_eq!(m.java_requirement().major, 17);
        assert_eq!(m.client_jar_id(), "1.0");
        assert!(m.client_download().is_some());
        let args = m.arguments.unwrap();
        assert_eq!(args.game.len(), 2);
        assert_eq!(args.jvm.len(), 2);
    }

    #[test]
    fn merge_child_plain_override_keeps_parent_natives() {
        use crate::rules::RuleContext;
        use lodestone_types::{Arch, Os, Platform};

        let parent = v(json!({
            "id": "1.16.5",
            "libraries": [
                { "name": "org.lwjgl:lwjgl:3.2.2",
                  "downloads": { "artifact": { "path": "lwjgl-3.2.2.jar", "url": "u", "sha1": "s", "size": 1 } } },
                { "name": "org.lwjgl:lwjgl:3.2.2",
                  "natives": { "linux": "natives-linux" },
                  "downloads": {
                      "artifact": { "path": "lwjgl-3.2.2.jar", "url": "u", "sha1": "s", "size": 1 },
                      "classifiers": { "natives-linux": { "path": "lwjgl-3.2.2-natives-linux.jar", "url": "u", "sha1": "s", "size": 1 } }
                  } }
            ]
        }));
        let child = v(json!({
            "id": "loader",
            "inheritsFrom": "1.16.5",
            "libraries": [{ "name": "org.lwjgl:lwjgl:3.2.3", "url": "https://example.org/" }]
        }));
        let m = child.merge_inherits(parent);
        assert_eq!(
            m.libraries.len(),
            2,
            "plain parent entry replaced, natives entry kept"
        );

        let ctx = RuleContext::new(Platform {
            os: Os::Linux,
            arch: Arch::X86_64,
        });
        let libs = crate::resolve_libraries(&m, &ctx);
        let cp: Vec<&str> = libs.classpath.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(
            cp,
            ["org/lwjgl/lwjgl/3.2.3/lwjgl-3.2.3.jar"],
            "no stale 3.2.2 jar"
        );
        assert_eq!(libs.natives.len(), 1);
        assert_eq!(
            libs.natives[0].artifact.path,
            "lwjgl-3.2.2-natives-linux.jar"
        );
    }

    #[test]
    fn merge_child_natives_entry_replaces_parent_natives_entry() {
        let parent = v(json!({ "id": "p", "libraries": [
            { "name": "a:b:1", "natives": { "linux": "natives-linux" } }
        ] }));
        let child = v(json!({ "id": "c", "libraries": [
            { "name": "a:b:2", "natives": { "linux": "natives-linux" } }
        ] }));
        let m = child.merge_inherits(parent);
        let names: Vec<&str> = m.libraries.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["a:b:2"]);
    }

    #[test]
    fn merge_keeps_legacy_parent_arguments() {
        let parent =
            v(json!({ "id": "old", "minecraftArguments": "--username ${auth_player_name}" }));
        let child = v(
            json!({ "id": "c", "inheritsFrom": "old", "arguments": { "jvm": ["-DFabricMcEmu= net.minecraft.client.main.Main "] } }),
        );
        let m = child.merge_inherits(parent);
        assert!(m.is_legacy_arguments());
        assert_eq!(m.arguments.unwrap().jvm.len(), 1);
    }

    #[test]
    fn merge_continues_chain() {
        let grand = v(json!({ "id": "g" }));
        let parent = v(json!({ "id": "p", "inheritsFrom": "g" }));
        let child = v(json!({ "id": "c", "inheritsFrom": "p" }));
        let m = child.merge_inherits(parent);
        assert_eq!(m.inherits_from.as_ref().map(McVersion::as_str), Some("g"));
        let m = m.merge_inherits(grand);
        assert_eq!(m.inherits_from, None);
        assert_eq!(m.client_jar_id(), "g", "the root's jar is the game jar");
    }

    #[test]
    fn parse_error_is_typed() {
        let err = VersionJson::parse(b"{").unwrap_err();
        assert_eq!(err.kind(), lodestone_types::ErrorKind::Parse);
    }
}
