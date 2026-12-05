//! The facade the UI and the CLI talk to: a Tokio runtime on its own threads, an event bus
//! and a job registry, in front of every backend crate.
//!
//! ```no_run
//! # fn main() -> lodestone_types::Result<()> {
//! use lodestone_core::{Core, CoreConfig, CoreEvent};
//! let core = Core::start(CoreConfig::default())?;
//! let mut events = core.subscribe();
//! // From any executor (GPUI's `cx.spawn`, `futures::executor::block_on`, ...):
//! let instances = futures::executor::block_on(core.instances().list())?;
//! # let _ = (instances, &mut events);
//! # Ok(()) }
//! ```
//!
//! # Adding a feature
//!
//! A feature is one module, `src/<feature>.rs`, registered with one `mod` line below. It
//! defines `pub struct <Feature>Api { services: Arc<CoreServices> }` and adds its entry
//! point with its own `impl Core { pub fn <feature>(&self) -> <Feature>Api }` block, so
//! `Core` itself never changes. Shared services (data dirs, HTTP, downloads, database,
//! instances, accounts, events, jobs) come from [`CoreServices`](services::CoreServices);
//! feature state lives in `services.state::<MyState>()`. New events are one line in
//! [`CoreEvent`] (it is `#[non_exhaustive]`).

mod accounts;
mod events;
mod instances;
mod java;
mod jobs;
mod launch;
mod onboarding;
mod services;
mod task;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
mod versions;

pub use accounts::AccountsApi;
pub use events::{CoreEvent, EVENT_CAPACITY, EventReceiver};
pub use instances::InstancesApi;
pub use java::JavaApi;
pub use jobs::{JobSnapshot, JobState, PROGRESS_INTERVAL, RECENT_JOBS};
pub use launch::{
    Activity, DryRun, KEPT_SESSION_LOGS, LOG_HISTORY, LaunchApi, LaunchSnapshot, PlayOptions,
    RunningGame,
};
pub use lodestone_launch::KILL_GRACE;
pub use onboarding::{OnboardingApi, OnboardingStatus};
pub use task::CoreTask;
pub use versions::{VersionList, VersionSummary, VersionsApi};

// What callers need from the backend crates, so the UI depends on `lodestone-core` alone.
pub use lodestone_auth::Account;
pub use lodestone_instance::{
    GlobalSettings, Instance, InstanceConfig, InstanceSettings, NewInstance, Resolution,
};
pub use lodestone_java::{JavaInstall, JavaRequirement, JavaSource};
pub use lodestone_launch::{GameExit, Level, LogLine, Stream, is_render_ready};
pub use lodestone_meta::VersionType;
pub use lodestone_store::DataDirs;
pub use lodestone_types as types;
/// Timestamps in [`LogLine::Event`].
pub use time::OffsetDateTime;

use lodestone_auth::AccountManager;
use lodestone_net::HttpClient;
use lodestone_store::Database;
use lodestone_types::{Error, JobId, Result};
use services::CoreServices;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

/// How to start a [`Core`].
#[derive(Debug, Clone, Default)]
pub struct CoreConfig {
    /// Data directory; `None` resolves `LODESTONE_DATA_DIR` or the platform default.
    pub data_dir: Option<PathBuf>,
    /// Don't refresh metadata from the network (the version list comes from the cache).
    /// Downloads a launch needs still happen.
    pub offline: bool,
    /// Size of the core's runtime: `None` keeps Tokio's defaults (one worker per core, up
    /// to 512 blocking threads). Tests use [`CoreConfig::small_runtime`].
    pub runtime: Option<RuntimeSize>,
}

/// Thread counts for the core's Tokio runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeSize {
    pub worker_threads: usize,
    pub max_blocking_threads: usize,
}

impl RuntimeSize {
    /// Enough for tests and fixtures, small enough to run many cores in parallel.
    pub const SMALL: RuntimeSize = RuntimeSize {
        worker_threads: 2,
        max_blocking_threads: 8,
    };
}

impl CoreConfig {
    /// A core rooted at `dir`.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: Some(dir.into()),
            ..Self::default()
        }
    }

    /// Use a small runtime ([`RuntimeSize::SMALL`]); for tests and fixtures.
    #[must_use]
    pub fn small_runtime(mut self) -> Self {
        self.runtime = Some(RuntimeSize::SMALL);
        self
    }

    #[must_use]
    pub fn offline(mut self, offline: bool) -> Self {
        self.offline = offline;
        self
    }
}

/// The running backend. Cheap to clone; every clone shares the same runtime and services.
/// The runtime shuts down when the last clone is dropped (running games are stopped).
#[derive(Clone)]
pub struct Core {
    inner: Arc<Inner>,
}

struct Inner {
    runtime: Option<tokio::runtime::Runtime>,
    services: Arc<CoreServices>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Safe from any context, including inside another runtime.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("data_dir", &self.inner.services.dirs.root)
            .field("offline", &self.inner.services.offline)
            .finish_non_exhaustive()
    }
}

impl Core {
    /// Create the data directory layout, open the database and start a multi-thread Tokio
    /// runtime on threads of its own. Call once, before the UI starts (it touches the disk).
    pub fn start(config: CoreConfig) -> Result<Core> {
        Self::start_inner(config, None)
    }

    /// [`start`](Self::start) with a prepared [`AccountManager`] (a fake sign-in backend and
    /// an in-memory secret store). Tests only.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn start_with_accounts(config: CoreConfig, accounts: AccountManager) -> Result<Core> {
        Self::start_inner(config, Some(accounts))
    }

    fn start_inner(config: CoreConfig, accounts: Option<AccountManager>) -> Result<Core> {
        let dirs = match config.data_dir {
            Some(dir) => DataDirs::at(dir),
            None => DataDirs::resolve()?,
        };
        dirs.ensure()?;
        let db = Database::open(&dirs.database())?;
        let http = HttpClient::new()?;
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.thread_name("lodestone-core").enable_all();
        if let Some(size) = config.runtime {
            builder
                .worker_threads(size.worker_threads.max(1))
                .max_blocking_threads(size.max_blocking_threads.max(1));
        }
        let runtime = builder
            .build()
            .map_err(|e| Error::other(format!("could not start the core runtime: {e}")))?;
        let accounts = accounts.unwrap_or_else(|| AccountManager::new(dirs.clone(), http.clone()));
        let services = CoreServices::new(
            dirs,
            config.offline,
            http,
            db,
            accounts,
            runtime.handle().clone(),
        );
        tracing::debug!(data_dir = %services.dirs.root.display(), offline = config.offline, "core started");
        Ok(Core {
            inner: Arc::new(Inner {
                runtime: Some(runtime),
                services: Arc::new(services),
            }),
        })
    }

    pub(crate) fn services(&self) -> &Arc<CoreServices> {
        &self.inner.services
    }

    /// The data directory layout.
    pub fn dirs(&self) -> &DataDirs {
        &self.inner.services.dirs
    }

    /// Whether metadata refreshes are disabled.
    pub fn is_offline(&self) -> bool {
        self.inner.services.offline
    }

    /// Run a future on the core runtime. The returned [`CoreTask`] can be awaited from any
    /// executor; dropping it cancels the work.
    pub fn run<T, F>(&self, f: F) -> CoreTask<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        self.inner.services.task(f)
    }

    /// Events emitted from now on.
    pub fn subscribe(&self) -> EventReceiver {
        self.inner.services.events.subscribe()
    }

    /// Running jobs and the most recently finished ones ([`RECENT_JOBS`]), oldest first.
    pub fn jobs(&self) -> Vec<JobSnapshot> {
        self.inner.services.jobs.snapshot()
    }

    /// One job, if it is running or recently finished.
    pub fn job(&self, id: JobId) -> Option<JobSnapshot> {
        self.inner.services.jobs.get(id)
    }

    /// Cancel a running job (no-op for unknown or finished ones). It ends with
    /// `ProgressKind::Cancelled`.
    pub fn cancel(&self, job: JobId) {
        self.inner.services.jobs.cancel(job);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[derive(Default)]
    struct Counter(std::sync::atomic::AtomicU32);

    fn core() -> (tempfile::TempDir, Core) {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start(CoreConfig::at(dir.path()).offline(true).small_runtime()).unwrap();
        (dir, core)
    }

    #[test]
    fn run_works_from_a_plain_thread_and_drop_cancels() {
        let (_dir, core) = core();
        // Needs the Tokio runtime (timers) yet is awaited by a non-Tokio executor.
        let value = futures::executor::block_on(core.run(async {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            Ok(42)
        }))
        .unwrap();
        assert_eq!(value, 42);

        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let task = core.run(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            let _keep = tx;
            Ok(())
        });
        drop(task);
        // The sender is dropped with the aborted future, long before its 60 s sleep ends.
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected),
            "dropping the task cancels it"
        );
    }

    #[test]
    fn state_slot_is_one_value_per_type() {
        let (_dir, core) = core();
        let a = core.services().state::<Counter>();
        a.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let b = core.services().state::<Counter>();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(b.0.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn dropping_the_core_inside_its_own_runtime_does_not_panic() {
        let (_dir, core) = core();
        let clone = core.clone();
        drop(core);
        // The last clone is dropped on a runtime thread.
        let handle = clone.services().runtime.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        handle.spawn(async move {
            drop(clone);
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    }
}
