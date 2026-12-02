//! The bridge to `lodestone-core`: load the library, mirror core events into the model and
//! forward user actions (Play, Stop, cancel). All core work runs on the core's runtime through
//! [`CoreTask`](lodestone_core::CoreTask)s awaited inside `cx.spawn`; nothing here blocks.

use super::{AppModel, InstanceKey, InstanceState, LibraryItem, LogStore, Notice, UnixSeconds};
use gpui_kit::{AppContext as _, Context, Entity};
use lodestone_core::types::{Error, JobId, JobKind, ProgressKind};
use lodestone_core::{Activity, Core, CoreEvent, Instance, JobSnapshot, RECENT_JOBS};
use std::collections::HashMap;
use std::time::Duration;

/// Events are applied in batches at most once per frame (~60 Hz).
pub const FRAME: Duration = Duration::from_millis(16);
/// Upper bound on events applied in one batch, so a flood can't stall a frame.
const MAX_BATCH: usize = 4096;

fn unix_now() -> UnixSeconds {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// A library card for an instance on disk.
pub fn library_item(instance: &Instance) -> LibraryItem {
    let config = &instance.config;
    LibraryItem {
        key: instance.id.clone(),
        name: config.name.clone(),
        version: config.game_version.clone(),
        loader: config.loader,
        group: config.group.clone(),
        icon: instance.icon_path(),
        last_played: config.last_played.map(|t| t.unix_timestamp()),
        state: InstanceState::Idle,
    }
}

impl AppModel {
    /// A model backed by `core`. The library loads once the shell connects it.
    pub fn with_core(core: Core) -> Self {
        let mut model = Self::new(Vec::new(), unix_now());
        model.core = Some(core);
        model
    }

    pub fn core(&self) -> Option<&Core> {
        self.core.as_ref()
    }

    /// Start listening to the core and load the library. Called once by the shell.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            return;
        };
        if self._pump.is_some() {
            return;
        }
        // Subscribe before the first load so no change in between is missed.
        let mut events = core.subscribe();
        self._pump = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = events.recv().await {
                let mut batch = vec![first];
                while batch.len() < MAX_BATCH {
                    match events.try_recv() {
                        Some(event) => batch.push(event),
                        None => break,
                    }
                }
                if this
                    .update(cx, |model, cx| model.apply_events(batch, cx))
                    .is_err()
                {
                    break;
                }
                // Coalesce whatever arrives in the next frame into one update.
                cx.background_executor().timer(FRAME).await;
            }
        }));
        self.refresh_library(cx);
    }

    /// The log buffers (created on first use).
    pub fn log_store(&mut self, cx: &mut Context<Self>) -> Entity<LogStore> {
        self.logs
            .get_or_insert_with(|| cx.new(|_| LogStore::default()))
            .clone()
    }

    /// Reload the instance list from the core. A newer refresh replaces (cancels) an older one.
    pub fn refresh_library(&mut self, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            return;
        };
        let task = core.instances().list();
        self._refresh = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |model, cx| match result {
                Ok(instances) => {
                    model.now = unix_now();
                    let items = instances.iter().map(library_item).collect();
                    model.set_library(items, cx);
                }
                Err(error) => model.notify_error("Couldn't load your instances", &error, cx),
            });
        }));
    }

    /// Show a just-created instance at once (the core's change event refreshes it again).
    pub fn instance_created(&mut self, instance: &Instance, cx: &mut Context<Self>) {
        if self.instance(&instance.id).is_none() {
            let mut library = self.library.clone();
            library.push(library_item(instance));
            self.set_library(library, cx);
        }
    }

    pub fn notify_error(
        &mut self,
        title: impl Into<String>,
        error: &Error,
        cx: &mut Context<Self>,
    ) {
        cx.emit(Notice::Error {
            title: title.into(),
            kind: error.kind(),
            message: error.to_string(),
        });
    }

    fn set_live(&mut self, key: &InstanceKey, state: InstanceState, cx: &mut Context<Self>) {
        if state == InstanceState::Idle {
            self.live.remove(key);
        } else {
            self.live.insert(key.clone(), state.clone());
        }
        self.update_item(key, |item| item.state = state, cx);
    }

    fn name_of(&self, key: &InstanceKey) -> String {
        self.instance(key)
            .map_or_else(|| key.to_string(), |item| item.name.clone())
    }

    /// Play: start the launch job (or, on mock data, toggle the running flag).
    pub fn play(&mut self, key: &InstanceKey, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            self.toggle_running(key, cx);
            return;
        };
        match core.launch().play(key) {
            Ok(job) => {
                self.launches.insert(key.clone(), job);
                if !self.live.contains_key(key) {
                    let state = InstanceState::Launching {
                        stage: "Preparing".into(),
                        progress: None,
                    };
                    self.set_live(key, state, cx);
                }
            }
            Err(error) => {
                let title = format!("Couldn't start {}", self.name_of(key));
                self.notify_error(title, &error, cx);
            }
        }
    }

    /// Stop: kill the game, or cancel a launch that is still installing.
    pub fn stop(&mut self, key: &InstanceKey, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            self.toggle_running(key, cx);
            return;
        };
        match core.launch().kill(key) {
            Ok(()) => {
                if self.live.get(key) == Some(&InstanceState::Running) {
                    self.set_live(key, InstanceState::Stopping, cx);
                }
            }
            Err(error) => {
                let title = format!("Couldn't stop {}", self.name_of(key));
                self.notify_error(title, &error, cx);
            }
        }
    }

    /// Play when idle, Stop when running or launching.
    pub fn play_or_stop(&mut self, key: &InstanceKey, cx: &mut Context<Self>) {
        let state = self.instance(key).map(|item| item.state.clone());
        match state {
            Some(InstanceState::Idle) => self.play(key, cx),
            Some(InstanceState::Running | InstanceState::Launching { .. }) => self.stop(key, cx),
            _ => {}
        }
    }

    pub fn cancel_job(&mut self, job: JobId, _cx: &mut Context<Self>) {
        if let Some(core) = &self.core {
            core.cancel(job);
        }
    }

    /// Jobs for the downloads popover, newest first.
    pub fn jobs(&self) -> impl Iterator<Item = &JobSnapshot> {
        self.jobs.values().rev()
    }

    /// The launch job of `key`, if one is running.
    pub fn launch_job(&self, key: &InstanceKey) -> Option<JobId> {
        self.launches.get(key).copied()
    }

    /// Apply a batch of core events (one notify per batch for each entity touched).
    pub fn apply_events(&mut self, events: Vec<CoreEvent>, cx: &mut Context<Self>) {
        let mut refresh = false;
        let mut resynced = false;
        let mut lines: HashMap<InstanceKey, Vec<lodestone_core::LogLine>> = HashMap::new();
        for event in events {
            match event {
                CoreEvent::Progress(progress) => {
                    self.apply_progress(progress.job, progress.kind, cx)
                }
                CoreEvent::InstancesChanged => refresh = true,
                CoreEvent::GameStarted { instance } => {
                    // Lines queued for the previous session belong to it, not this one.
                    lines.remove(&instance);
                    let store = self.log_store(cx);
                    store.update(cx, |store, cx| store.reset(&instance, cx));
                    self.set_live(&instance, InstanceState::Running, cx);
                }
                // After a resync the snapshot already holds this batch's lines.
                CoreEvent::Log { .. } if resynced => {}
                CoreEvent::Log { instance, line } => lines.entry(instance).or_default().push(line),
                CoreEvent::GameExited { instance, exit } => {
                    if let Some(batch) = lines.remove(&instance) {
                        let store = self.log_store(cx);
                        store.update(cx, |store, cx| store.append(&instance, &batch, cx));
                    }
                    self.set_live(&instance, InstanceState::Idle, cx);
                    if exit.abnormal {
                        let mut message = match (exit.code, exit.signal) {
                            (Some(code), _) => format!("It exited with code {code}."),
                            (None, Some(signal)) => format!("It was ended by signal {signal}."),
                            (None, None) => "It ended unexpectedly.".to_owned(),
                        };
                        if let Some(report) = &exit.crash_report {
                            message.push_str(&format!(" Crash report: {}", report.display()));
                        }
                        cx.emit(Notice::Error {
                            title: format!("{} crashed", self.name_of(&instance)),
                            kind: lodestone_core::types::ErrorKind::Process,
                            message,
                        });
                    }
                }
                CoreEvent::Lagged { .. } => {
                    lines.clear();
                    self.resync(cx);
                    resynced = true;
                    refresh = true;
                }
                _ => {}
            }
        }
        if !lines.is_empty() {
            let store = self.log_store(cx);
            store.update(cx, |store, cx| {
                for (key, batch) in &lines {
                    store.append(key, batch, cx);
                }
            });
        }
        if refresh {
            self.refresh_library(cx);
        }
    }

    fn apply_progress(&mut self, job: JobId, kind: ProgressKind, cx: &mut Context<Self>) {
        if let ProgressKind::Started {
            kind: job_kind,
            title,
        } = &kind
        {
            self.jobs.insert(
                job,
                JobSnapshot::started(job, job_kind.clone(), title.clone()),
            );
            if let JobKind::Launch { instance } = job_kind {
                self.launches.insert(instance.clone(), job);
            }
        }
        let Some(snapshot) = self.jobs.get_mut(&job) else {
            return;
        };
        snapshot.apply(&kind);
        let snapshot = snapshot.clone();
        let terminal = kind.is_terminal();
        if terminal {
            self.prune_jobs();
        }

        let JobKind::Launch { instance } = &snapshot.kind else {
            if let ProgressKind::Failed { error, message } = &kind {
                cx.emit(Notice::Error {
                    title: format!("{} failed", snapshot.title),
                    kind: *error,
                    message: message.clone(),
                });
            }
            cx.notify();
            return;
        };
        let instance = instance.clone();
        if terminal {
            if self.launches.get(&instance) == Some(&job) {
                self.launches.remove(&instance);
            }
            // The game may already be running (GameStarted came first); otherwise idle.
            if matches!(
                self.live.get(&instance),
                Some(InstanceState::Launching { .. })
            ) {
                self.set_live(&instance, InstanceState::Idle, cx);
            }
            if let ProgressKind::Failed { error, message } = &kind {
                cx.emit(Notice::Error {
                    title: format!("Couldn't launch {}", self.name_of(&instance)),
                    kind: *error,
                    message: message.clone(),
                });
            }
            cx.notify();
        } else if !matches!(
            self.live.get(&instance),
            Some(InstanceState::Running | InstanceState::Stopping)
        ) {
            let state = InstanceState::Launching {
                stage: snapshot.stage.clone().unwrap_or_else(|| "Preparing".into()),
                progress: snapshot.fraction(),
            };
            self.set_live(&instance, state, cx);
        } else {
            cx.notify();
        }
    }

    /// Keep running jobs and the newest finished ones.
    fn prune_jobs(&mut self) {
        let finished: Vec<JobId> = self
            .jobs
            .values()
            .filter(|j| !j.state.is_running())
            .map(|j| j.id)
            .collect();
        let excess = finished.len().saturating_sub(RECENT_JOBS);
        for id in finished.into_iter().take(excess) {
            self.jobs.remove(&id);
        }
    }

    /// Events were missed: rebuild jobs, live states and logs from the core's snapshots.
    fn resync(&mut self, cx: &mut Context<Self>) {
        let Some(core) = self.core.clone() else {
            return;
        };
        self.jobs = core.jobs().into_iter().map(|j| (j.id, j)).collect();
        self.launches.clear();
        let keys: Vec<InstanceKey> = self.library.iter().map(|i| i.key.clone()).collect();
        for key in &keys {
            let state = match core.launch().activity(key) {
                Activity::Running(_) => InstanceState::Running,
                Activity::Launching { job } => {
                    self.launches.insert(key.clone(), job);
                    let snapshot = self.jobs.get(&job);
                    InstanceState::Launching {
                        stage: snapshot
                            .and_then(|j| j.stage.clone())
                            .unwrap_or_else(|| "Preparing".into()),
                        progress: snapshot.and_then(JobSnapshot::fraction),
                    }
                }
                _ => InstanceState::Idle,
            };
            self.set_live(key, state, cx);
        }
        let store = self.log_store(cx);
        let mut with_logs: Vec<InstanceKey> = store.read(cx).keys().cloned().collect();
        with_logs.extend(core.launch().running().into_iter().map(|g| g.instance));
        with_logs.sort();
        with_logs.dedup();
        for key in with_logs {
            let lines = core.launch().logs(&key);
            store.update(cx, |store, cx| store.replace(&key, &lines, cx));
        }
        cx.notify();
    }
}
