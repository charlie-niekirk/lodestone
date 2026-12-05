//! `core.onboarding()`: whether this is the first run, remembering that onboarding is done,
//! and choosing the data location before anything is downloaded. PR-109's first-run
//! onboarding dialog is built on this.

use crate::Core;
use crate::services::CoreServices;
use crate::task::CoreTask;
use lodestone_store::{DATA_DIR_ENV, DataDirs, atomic_write};
use lodestone_types::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// Marker written into the data directory once onboarding was completed or skipped.
pub(crate) const DONE_FILE: &str = "onboarding";

/// What the onboarding dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnboardingStatus {
    /// First run: onboarding has not been completed or skipped, and there is no
    /// `settings.toml` from an earlier version of the launcher.
    pub needed: bool,
    /// The data directory this core is running on.
    pub data_dir: PathBuf,
    /// A folder chosen with [`OnboardingApi::set_data_location`] that the next start will use
    /// instead of [`data_dir`](Self::data_dir).
    pub next_data_dir: Option<PathBuf>,
    /// Why the location can't be changed from the app (set by the environment or the command
    /// line); `None` when it can.
    pub location_locked: Option<String>,
}

#[derive(Clone)]
pub struct OnboardingApi {
    services: Arc<CoreServices>,
}

impl Core {
    pub fn onboarding(&self) -> OnboardingApi {
        OnboardingApi {
            services: self.services().clone(),
        }
    }
}

/// Where the data-location pointer lives; tests point it into a temp dir so they never touch
/// the real launcher data.
#[derive(Default)]
struct OnboardingState {
    pointer_root: Mutex<Option<PathBuf>>,
}

impl OnboardingApi {
    /// Whether to show onboarding, and where the data lives.
    pub fn status(&self) -> CoreTask<OnboardingStatus> {
        let services = self.services.clone();
        self.services.task(async move {
            tokio::task::spawn_blocking(move || status(&services))
                .await
                .map_err(|e| Error::other(format!("onboarding status task failed: {e}")))
        })
    }

    /// Remember that onboarding was completed or skipped: it is never shown again.
    pub fn complete(&self) -> CoreTask<()> {
        let path = self.services.dirs.root.join(DONE_FILE);
        self.services.mutation(async move {
            tokio::task::spawn_blocking(move || atomic_write(&path, b"completed\n"))
                .await
                .map_err(|e| Error::other(format!("onboarding task failed: {e}")))?
        })
    }

    /// Make `dir` the data directory from the next start on (nothing is moved: use it before
    /// anything is downloaded). Creates the folder and checks it is writable. Returns the
    /// folder. Fails when the location is locked ([`OnboardingStatus::location_locked`]).
    pub fn set_data_location(&self, dir: PathBuf) -> CoreTask<PathBuf> {
        let services = self.services.clone();
        self.services.mutation(async move {
            tokio::task::spawn_blocking(move || set_data_location(&services, &dir))
                .await
                .map_err(|e| Error::other(format!("data location task failed: {e}")))?
        })
    }

    /// Keep the data-location pointer under `root` instead of the platform default folder.
    /// Tests only.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn use_pointer_root(&self, root: PathBuf) {
        *self
            .services
            .state::<OnboardingState>()
            .pointer_root
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(root);
    }
}

/// `Ok(root)` of the folder holding the pointer file, or `Err(reason)` when the location can't
/// be changed.
fn pointer_root(services: &CoreServices) -> std::result::Result<PathBuf, String> {
    let state = services.state::<OnboardingState>();
    if let Some(root) = state
        .pointer_root
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    {
        return Ok(root);
    }
    if std::env::var_os(DATA_DIR_ENV).is_some_and(|v| !v.is_empty()) {
        return Err(format!(
            "It is set by the {DATA_DIR_ENV} environment variable."
        ));
    }
    let default = DataDirs::resolve_with(None).map_err(|e| e.to_string())?;
    let chosen = DataDirs::read_location_pointer(&default.root);
    if services.dirs.root == default.root || chosen.as_deref() == Some(&services.dirs.root) {
        Ok(default.root)
    } else {
        Err("It was chosen when Lodestone was started.".to_owned())
    }
}

fn status(services: &CoreServices) -> OnboardingStatus {
    let root = &services.dirs.root;
    let done =
        root.join(DONE_FILE).exists() || root.join(lodestone_instance::SETTINGS_FILE).exists();
    let (next_data_dir, location_locked) = match pointer_root(services) {
        Ok(pointer) => {
            let next = DataDirs::read_location_pointer(&pointer).filter(|chosen| chosen != root);
            (next, None)
        }
        Err(reason) => (None, Some(reason)),
    };
    OnboardingStatus {
        needed: !done,
        data_dir: root.clone(),
        next_data_dir,
        location_locked,
    }
}

fn set_data_location(services: &CoreServices, dir: &Path) -> Result<PathBuf> {
    let pointer = pointer_root(services).map_err(|reason| {
        Error::Unsupported(format!("The data location can't be changed here. {reason}"))
    })?;
    if !dir.is_absolute() {
        return Err(Error::Unsupported(
            "Choose a full folder path (for example /Users/you/Lodestone).".into(),
        ));
    }
    std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    // Writable? (A read-only folder would only fail later, in the middle of a download.)
    let probe = dir.join(format!(
        ".lodestone-write-test-{}",
        lodestone_store::unique_suffix()
    ));
    std::fs::write(&probe, b"").map_err(|e| Error::io(dir, e))?;
    let _ = std::fs::remove_file(&probe);
    let dir = dir.canonicalize().map_err(|e| Error::io(dir, e))?;
    DataDirs::write_location_pointer(&pointer, &dir)?;
    tracing::info!(dir = %dir.display(), "data location chosen");
    Ok(dir)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use crate::{Core, CoreConfig};

    fn core() -> (tempfile::TempDir, Core) {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start(
            CoreConfig::at(dir.path().join("data"))
                .offline(true)
                .small_runtime(),
        )
        .unwrap();
        (dir, core)
    }

    #[test]
    fn needed_until_completed_and_never_again() {
        let (_dir, core) = core();
        let status = futures::executor::block_on(core.onboarding().status()).unwrap();
        assert!(status.needed);
        assert_eq!(status.data_dir, core.dirs().root);

        futures::executor::block_on(core.onboarding().complete()).unwrap();
        assert!(
            !futures::executor::block_on(core.onboarding().status())
                .unwrap()
                .needed
        );
    }

    #[test]
    fn an_existing_settings_file_means_not_a_first_run() {
        let (_dir, core) = core();
        std::fs::write(core.dirs().root.join(lodestone_instance::SETTINGS_FILE), "").unwrap();
        assert!(
            !futures::executor::block_on(core.onboarding().status())
                .unwrap()
                .needed
        );
    }

    #[test]
    fn an_explicit_data_dir_cannot_be_changed() {
        let (dir, core) = core();
        let status = futures::executor::block_on(core.onboarding().status()).unwrap();
        assert!(status.location_locked.is_some(), "{status:?}");
        let err =
            futures::executor::block_on(core.onboarding().set_data_location(dir.path().join("x")));
        assert!(err.is_err());
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn choosing_a_location_writes_a_pointer_and_reports_it() {
        let (dir, core) = core();
        let default_root = dir.path().join("default-root");
        core.onboarding().use_pointer_root(default_root.clone());
        let chosen = dir.path().join("my games");

        let status = futures::executor::block_on(core.onboarding().status()).unwrap();
        assert_eq!(status.location_locked, None);
        assert_eq!(status.next_data_dir, None);

        let saved =
            futures::executor::block_on(core.onboarding().set_data_location(chosen.clone()))
                .unwrap();
        assert!(saved.is_dir());
        let status = futures::executor::block_on(core.onboarding().status()).unwrap();
        assert_eq!(status.next_data_dir, Some(saved.clone()));
        assert_eq!(
            lodestone_store::DataDirs::read_location_pointer(&default_root),
            Some(saved)
        );

        // Relative paths are refused and leave the pointer alone.
        assert!(
            futures::executor::block_on(core.onboarding().set_data_location("relative".into()))
                .is_err()
        );
    }
}
