//! Java runtimes for Minecraft: find installed JREs, download Mojang's own runtimes, fall back to
//! Eclipse Temurin where Mojang publishes none, and pick runtime and CPU architecture per version.
//!
//! * [`probe`] / [`discover`] — what Java is on this machine.
//! * [`RuntimeManager::ensure`] — the Java a version should launch with, installing it if needed.
//!   The caller supplies the [`Arch`](lodestone_types::Arch): on Apple Silicon, versions whose
//!   natives have no arm64 build run an x86_64 JVM under Rosetta
//!   (see `lodestone_meta::effective_platform`).
//!
//! Lodestone's own runtimes live under `<data>/java/<component>/<platform>/` (Mojang) and
//! `<data>/java/temurin-<major>/<os>-<arch>/` (Temurin). A `.lodestone-runtime.json` marker is
//! written last, so a directory without it is an interrupted install and is replaced.

mod adoptium;
mod discover;
mod install;
mod manager;
mod mojang;
mod probe;
#[cfg(all(test, unix))]
mod testutil;

pub use adoptium::{ADOPTIUM_API_URL, AdoptiumRelease, select_release as select_adoptium_release};
pub use discover::{DiscoverEnv, discover, discover_with, find_java_binary};
pub use install::MARKER_FILE;
pub use lodestone_meta::JavaRequirement;
pub use lodestone_types as types;
pub use manager::{Endpoints, RuntimeManager};
pub use mojang::{
    MOJANG_RUNTIME_INDEX_URL, MojangSelection, RuntimeIndex, RuntimeManifest, component_for_major,
    platform_key,
};
pub use probe::{JavaInstall, JavaSource, PROBE_TIMEOUT, probe};
