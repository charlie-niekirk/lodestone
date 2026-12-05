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

/// Where the data-location pointer lives. Tests never use the real platform folder: they point
/// it into a temp dir ([`OnboardingApi::use_pointer_root`]) or lock it.
#[derive(Default)]
enum Pointer {
    /// The real platform default folder.
    #[default]
    Platform,
    #[cfg(any(test, feature = "test-support"))]
    Root(PathBuf),
    #[cfg(any(test, feature = "test-support"))]
    Locked,
}

#[derive(Default)]
struct OnboardingState {
    pointer: Mutex<Pointer>,
    /// Files this core copied into the chosen folder; later copies may replace those (and only
    /// those), so a folder that already had accounts is never overwritten.
    carried: Mutex<Vec<PathBuf>>,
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
    ///
    /// When a new data folder was chosen, the marker and the accounts added so far move along
    /// with it (copied, not moved), so the next start there is not a first run and keeps them.
    pub fn complete(&self) -> CoreTask<()> {
        let services = self.services.clone();
        self.services.mutation(async move {
            tokio::task::spawn_blocking(move || {
                atomic_write(&services.dirs.root.join(DONE_FILE), b"completed\n")?;
                carry_over(&services)
            })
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
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn use_pointer_root(&self, root: PathBuf) {
        *self
            .services
            .state::<OnboardingState>()
            .pointer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Pointer::Root(root);
    }

    /// Behave as if the data folder was fixed by the environment or command line. Tests only.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn lock_location(&self) {
        *self
            .services
            .state::<OnboardingState>()
            .pointer
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Pointer::Locked;
    }
}

/// `Ok(root)` of the folder holding the pointer file, or `Err(reason)` when the location can't
/// be changed.
fn pointer_root(services: &CoreServices) -> std::result::Result<PathBuf, String> {
    let state = services.state::<OnboardingState>();
    match &*state.pointer.lock().unwrap_or_else(PoisonError::into_inner) {
        Pointer::Platform => {}
        #[cfg(any(test, feature = "test-support"))]
        Pointer::Root(root) => return Ok(root.clone()),
        #[cfg(any(test, feature = "test-support"))]
        Pointer::Locked => return Err("It was chosen when Lodestone was started.".to_owned()),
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
    carry_over(services)?;
    Ok(dir)
}

/// Files that must follow the user to a newly chosen data folder: the onboarding marker and the
/// accounts added so far (`accounts.toml`, and `secrets.toml` when the secret store is the 0600
/// file fallback). Copies, never moves, and never replaces a file the folder already had.
const CARRIED: [&str; 3] = [DONE_FILE, "accounts.toml", "secrets.toml"];

fn carry_over(services: &CoreServices) -> Result<()> {
    let Ok(pointer) = pointer_root(services) else {
        return Ok(());
    };
    let root = &services.dirs.root;
    let Some(dest) = DataDirs::read_location_pointer(&pointer).filter(|dest| dest != root) else {
        return Ok(());
    };
    let state = services.state::<OnboardingState>();
    for name in CARRIED {
        let from = root.join(name);
        let to = dest.join(name);
        let bytes = match std::fs::read(&from) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io(&from, e)),
        };
        let mut carried = state.carried.lock().unwrap_or_else(PoisonError::into_inner);
        if to.exists() && !carried.contains(&to) {
            continue;
        }
        write_private(&to, &bytes, name == "secrets.toml")?;
        if !carried.contains(&to) {
            carried.push(to);
        }
    }
    Ok(())
}

/// Atomic write; `private` files are 0600 from the moment they exist (Unix).
fn write_private(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    lodestone_store::atomic_write_with(path, |file| {
        use std::io::Write as _;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        #[cfg(not(unix))]
        let _ = private;
        file.write_all(bytes)
    })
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
        core.onboarding()
            .use_pointer_root(dir.path().join("default-root"));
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
        core.onboarding().lock_location();
        let status = futures::executor::block_on(core.onboarding().status()).unwrap();
        assert!(status.location_locked.is_some(), "{status:?}");
        let err =
            futures::executor::block_on(core.onboarding().set_data_location(dir.path().join("x")));
        assert!(err.is_err());
    }

    #[test]
    fn choosing_a_location_writes_a_pointer_and_reports_it() {
        let (dir, core) = core();
        let default_root = dir.path().join("default-root");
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

    #[cfg(feature = "test-support")]
    #[test]
    fn the_new_folder_gets_the_marker_and_accounts_and_is_not_a_first_run() {
        use crate::testing::{FAKE_CLIENT_ID, FAKE_PLAYER_NAME, FakeAuth, TestCore};
        let auth = FakeAuth::start().with_file_secrets();
        auth.mount_sign_in();
        let tc = TestCore::with_auth(&auth, Some(FAKE_CLIENT_ID), true);
        let accounts = tc.core.accounts();
        let prompt = futures::executor::block_on(accounts.begin_device_code()).unwrap();
        futures::executor::block_on(accounts.finish_device_code(prompt)).unwrap();

        let chosen = tc.dir.path().join("new-home");
        let chosen =
            futures::executor::block_on(tc.core.onboarding().set_data_location(chosen)).unwrap();
        futures::executor::block_on(tc.core.onboarding().complete()).unwrap();

        // The next start resolves to the chosen folder: no onboarding, the account is there.
        let second = Core::start(CoreConfig::at(&chosen).offline(true).small_runtime()).unwrap();
        let status = futures::executor::block_on(second.onboarding().status()).unwrap();
        assert!(!status.needed, "{status:?}");
        let listed = futures::executor::block_on(second.accounts().list()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].profile.name, FAKE_PLAYER_NAME);
        // The fallback secrets file came along, still private; the originals are kept.
        let secrets = chosen.join("secrets.toml");
        assert!(secrets.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&secrets).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(tc.dir.path().join("accounts.toml").is_file());
        assert!(tc.dir.path().join("secrets.toml").is_file());
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn an_account_added_after_choosing_the_folder_still_follows() {
        use crate::testing::{FAKE_CLIENT_ID, FakeAuth, TestCore};
        let auth = FakeAuth::start();
        auth.mount_sign_in();
        let tc = TestCore::with_auth(&auth, Some(FAKE_CLIENT_ID), true);
        let chosen = futures::executor::block_on(
            tc.core
                .onboarding()
                .set_data_location(tc.dir.path().join("new-home")),
        )
        .unwrap();
        // Back in step 1 after step 3: sign in now, then finish.
        let accounts = tc.core.accounts();
        let prompt = futures::executor::block_on(accounts.begin_device_code()).unwrap();
        futures::executor::block_on(accounts.finish_device_code(prompt)).unwrap();
        futures::executor::block_on(tc.core.onboarding().complete()).unwrap();
        assert!(chosen.join("accounts.toml").is_file());
        assert!(chosen.join("onboarding").is_file());
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn a_folder_that_already_has_accounts_keeps_them() {
        use crate::testing::{FAKE_CLIENT_ID, FakeAuth, TestCore};
        let auth = FakeAuth::start();
        auth.mount_sign_in();
        let tc = TestCore::with_auth(&auth, Some(FAKE_CLIENT_ID), true);
        let existing = tc.dir.path().join("existing");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::write(existing.join("accounts.toml"), "# theirs\n").unwrap();
        let accounts = tc.core.accounts();
        let prompt = futures::executor::block_on(accounts.begin_device_code()).unwrap();
        futures::executor::block_on(accounts.finish_device_code(prompt)).unwrap();
        futures::executor::block_on(tc.core.onboarding().set_data_location(existing.clone()))
            .unwrap();
        futures::executor::block_on(tc.core.onboarding().complete()).unwrap();
        assert_eq!(
            std::fs::read_to_string(existing.join("accounts.toml")).unwrap(),
            "# theirs\n"
        );
        assert!(existing.join("onboarding").is_file());
    }
}
