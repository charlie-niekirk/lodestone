//! Mojang launcher metadata as a **pure** data model: the version manifest, version JSONs
//! (vanilla and loader profiles), `inheritsFrom` merging, rule evaluation, library and natives
//! resolution, argument templating and asset indexes.
//!
//! This crate does no I/O. Callers fetch bytes (see `lodestone-net`) and hand them to the
//! `parse` functions here. Every behaviour is driven by the version JSON itself; nothing is
//! derived from the version id string (Minecraft uses ids such as `1.20.1` and `26.1`).
//!
//! Typical flow for a launch:
//!
//! 1. [`VersionManifest::parse`] → pick a [`ManifestEntry`].
//! 2. [`VersionJson::parse`] the entry's JSON; for a loader profile, [`VersionJson::merge_inherits`]
//!    it over its parent.
//! 3. [`effective_platform`] (via [`needs_rosetta`]) picks the platform to run as: `x86_64`
//!    under Rosetta on Apple Silicon for versions without arm64 natives.
//! 4. [`resolve_libraries`] → classpath + natives; [`build_arguments`] → JVM and game args.

pub use lodestone_types as types;

mod arguments;
mod assets;
mod library;
mod manifest;
mod rules;
mod time_serde;
mod version;

pub use arguments::{
    ArgValue, ArgVars, Argument, Arguments, ArgumentsSection, build_arguments,
    default_user_jvm_arguments,
};
pub use assets::{AssetIndex, AssetObject};
pub use library::{
    DownloadArtifact, ExtractRules, Library, LibraryArtifact, LibraryDownloads, NativeArtifact,
    ResolvedLibraries, effective_platform, maven_path, needs_rosetta, resolve_libraries,
};
pub use manifest::{Latest, ManifestEntry, VersionManifest, VersionType};
pub use rules::{
    Features, OsRule, Rule, RuleAction, RuleContext, VersionRange, feature, rules_allow,
};
pub use version::{
    AssetIndexRef, Download, JavaRequirement, JavaVersion, LoggingConfig, LoggingFile, VersionJson,
};

/// Mojang's version manifest (v2 carries `sha1` and `complianceLevel` per entry).
pub const VERSION_MANIFEST_URL: &str =
    "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

/// Base URL for asset objects: `<RESOURCES_URL>/<hash[0..2]>/<hash>`.
pub const RESOURCES_URL: &str = "https://resources.download.minecraft.net";

/// Default Maven repository for libraries that carry no `downloads` and no `url`.
pub const LIBRARIES_URL: &str = "https://libraries.minecraft.net";
