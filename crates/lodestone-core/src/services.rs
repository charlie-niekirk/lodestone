//! [`CoreServices`]: what feature modules share. Features take what they need from here and
//! keep their own state in [`CoreServices::state`]; they never add fields to `Core`.

use crate::events::{CoreEvent, EventBus};
use crate::jobs::JobRegistry;
use crate::task::CoreTask;
use lodestone_auth::AccountManager;
use lodestone_instance::InstanceManager;
use lodestone_java::RuntimeManager;
use lodestone_launch::{LaunchDeps, VersionService};
use lodestone_net::{DownloadManager, HttpClient};
use lodestone_store::{DataDirs, Database};
use lodestone_types::{JobId, JobKind, ProgressSink, Result};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::runtime::Handle;

/// Shared services, one per [`Core`](crate::Core). Cheap to reach from any feature module
/// (`pub(crate)`); every field is itself cheap to clone or meant to be borrowed.
pub(crate) struct CoreServices {
    pub(crate) dirs: DataDirs,
    /// No network for refreshable metadata (the version manifest is read from cache).
    pub(crate) offline: bool,
    #[allow(dead_code)] // for feature modules (content, news, ...)
    pub(crate) http: HttpClient,
    pub(crate) downloads: DownloadManager,
    pub(crate) java: RuntimeManager,
    /// Caches and playtime only; files are the source of truth.
    #[allow(dead_code)] // for feature modules (playtime, content cache, ...)
    pub(crate) db: Database,
    pub(crate) instances: InstanceManager,
    pub(crate) accounts: AccountManager,
    pub(crate) events: EventBus,
    pub(crate) jobs: Arc<JobRegistry>,
    pub(crate) runtime: Handle,
    state: Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl CoreServices {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        dirs: DataDirs,
        offline: bool,
        http: HttpClient,
        db: Database,
        accounts: AccountManager,
        runtime: Handle,
    ) -> Self {
        let downloads = DownloadManager::new(http.clone(), Default::default());
        let java = RuntimeManager::new(dirs.clone(), http.clone(), downloads.clone());
        let events = EventBus::new();
        Self {
            instances: InstanceManager::new(dirs.clone()),
            jobs: Arc::new(JobRegistry::new(events.clone())),
            dirs,
            offline,
            http,
            downloads,
            java,
            db,
            accounts,
            events,
            runtime,
            state: Mutex::default(),
        }
    }

    pub(crate) fn emit(&self, event: CoreEvent) {
        self.events.emit(event);
    }

    /// Install dependencies, sharing this core's download manager.
    pub(crate) fn launch_deps(&self) -> LaunchDeps {
        LaunchDeps {
            dirs: self.dirs.clone(),
            downloads: self.downloads.clone(),
            java: self.java.clone(),
        }
    }

    pub(crate) fn versions(&self) -> VersionService {
        VersionService::new(self.dirs.clone(), self.downloads.clone())
    }

    /// The per-feature state slot: one `T` per core, created on first use.
    pub(crate) fn state<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        let mut map = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = map
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(T::default()) as Arc<dyn Any + Send + Sync>)
            .clone();
        drop(map);
        // The map only ever stores a `T` under `TypeId::of::<T>()`.
        match slot.downcast::<T>() {
            Ok(state) => state,
            Err(_) => unreachable!("state slot holds another type"),
        }
    }

    /// Run `f` on the core runtime.
    pub(crate) fn task<T, F>(&self, f: F) -> CoreTask<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        CoreTask::spawned(self.runtime.spawn(f))
    }

    /// Run a change (a write) on the core runtime. It always runs to completion: dropping the
    /// returned task only drops the result, so a closed dialog can't leave half-written files.
    pub(crate) fn mutation<T, F>(&self, f: F) -> CoreTask<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        CoreTask::uncancellable(self.runtime.spawn(f))
    }

    /// Run `work` as a job (progress in the downloads popover, cancellable by id).
    pub(crate) fn job<T, F, Fut>(
        &self,
        kind: JobKind,
        title: String,
        work: F,
    ) -> (JobId, CoreTask<T>)
    where
        T: Send + 'static,
        F: FnOnce(ProgressSink) -> Fut,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.jobs.spawn(&self.runtime, kind, title, work)
    }
}
