//! Shared contract for every Lodestone crate.
//!
//! **Rules:** this crate has no I/O and no async runtime. Changes are
//! *additive only* — never rename or remove a public item without an
//! orchestrator-approved migration PR. Mark new enums `#[non_exhaustive]`.

pub mod account;
pub mod content;
pub mod error;
pub mod hashes;
pub mod ids;
pub mod loader;
pub mod platform;
pub mod progress;
pub mod secret;

pub use account::{AccountKind, LaunchIdentity, PlayerProfile};
pub use content::{
    ContentFile, ContentKind, ContentProvider, ContentSource, ContentVersion, Dependency,
    DependencyKind, Project, ProjectSummary, ReleaseChannel, SearchPage, SearchQuery, SearchSort,
    VersionFilter,
};
pub use error::{Error, ErrorKind, Result};
pub use hashes::{HashAlgo, Hashes};
pub use ids::{AccountId, InstanceId, JobId, McVersion, ProjectId, VersionId};
pub use loader::{
    Loader, LoaderInstallOutcome, LoaderInstallRequest, LoaderInstaller, LoaderVersionInfo,
};
pub use platform::{Arch, Os, Platform};
pub use progress::{JobKind, ProgressEvent, ProgressKind, ProgressSink};
pub use secret::Secret;

/// Product name shown in UI and logs.
pub const PRODUCT_NAME: &str = "Lodestone";

/// Public repository slug, used in the User-Agent string Modrinth asks for.
pub const REPO_SLUG: &str = "charlie-niekirk/lodestone";

/// `charlie-niekirk/lodestone/<version>` — the User-Agent for every HTTP request.
pub fn user_agent() -> String {
    format!("{REPO_SLUG}/{}", env!("CARGO_PKG_VERSION"))
}
