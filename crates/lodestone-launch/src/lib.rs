//! Install pipeline, command line construction, process spawn and log streaming.
//!
//! A launch is four steps, each usable on its own:
//!
//! 1. [`VersionService`] fetches and caches the manifest and version JSONs (`inheritsFrom`
//!    resolved); [`plan_install`] turns a version into an [`InstallPlan`] for one instance —
//!    on Apple Silicon, versions without arm64 natives are planned for `x86_64` (Rosetta).
//! 2. [`install`] downloads and verifies everything, extracts natives, prepares legacy
//!    assets and ensures the right Java runtime, giving an [`Installed`].
//! 3. [`build_launch`] builds the exact [`LaunchPlan`] (pure; [`LaunchPlan::redacted`] is
//!    safe to show).
//! 4. [`spawn`] starts the game; [`GameProcess::logs`] streams parsed log4j events and
//!    [`GameProcess::wait`] reports the [`GameExit`].
//!
//! Everything is data-driven from the version JSON: nothing is inferred from version ids.

mod command;
mod compat;
mod files;
mod install;
mod log4j;
mod process;
mod ready;
mod versions;

pub use command::{
    LAUNCHER_NAME, LAUNCHER_VERSION, LaunchOptions, LaunchPlan, QuickPlay, REDACTED, build_launch,
    build_launch_with, split_command,
};
pub use files::{NATIVES_MARKER, extract_natives, map_legacy_assets};
pub use install::{
    InstallPlan, Installed, LaunchDeps, LogConfig, NATIVES_DIR, PlannedAssets, install,
    plan_install,
};
pub use lodestone_types as types;
pub use log4j::{Level, Log4jParser, LogLine, Stream};
pub use process::{GameExit, GameProcess, HOOK_TIMEOUT, Hooks, KILL_GRACE, spawn};
pub use ready::{RENDER_READY_PATTERNS, is_render_ready};
pub use versions::{MANIFEST_FILE, VersionService};
