//! `core.launch()`: Play (install + start as one job), running games, logs and Stop.
//!
//! Play is a [`JobKind::Launch`] job: resolve → install (downloads, natives, Java) → spawn.
//! Once the process exists it is registered as running, [`CoreEvent::GameStarted`] is emitted
//! and the job finishes. A watcher task then owns the [`GameProcess`]: it streams
//! [`CoreEvent::Log`] lines (also kept in a ring buffer, [`LaunchApi::logs`]), forwards Stop
//! requests, and emits [`CoreEvent::GameExited`]. Dropping the core stops running games.

use crate::Core;
use crate::accounts::{identity_for_play, placeholder_identity};
use crate::events::CoreEvent;
use crate::services::CoreServices;
use crate::task::CoreTask;
use futures::StreamExt;
use lodestone_instance::{Instance, effective_settings};
use lodestone_launch::{
    GameExit, GameProcess, Hooks, Installed, LogLine, Stream, build_launch, install, plan_install,
    spawn,
};
use lodestone_types::{Error, InstanceId, JobId, JobKind, Loader, Platform, ProgressSink, Result};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;
use tokio::sync::mpsc;

/// Lines of output kept per instance (the current or last session).
pub const LOG_HISTORY: usize = 50_000;

/// A game that is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningGame {
    pub instance: InstanceId,
    pub pid: Option<u32>,
    pub started: SystemTime,
}

/// What an instance is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Activity {
    Idle,
    /// Play was pressed: installing/starting under this job.
    Launching {
        job: JobId,
    },
    Running(RunningGame),
    /// Being deleted.
    Busy,
}

/// Options for [`LaunchApi::play_with`].
#[derive(Debug, Clone, Default)]
pub struct PlayOptions {
    /// Play as this offline development profile (saved as an account). Debug builds only.
    pub dev_offline: Option<String>,
}

/// What [`LaunchApi::dry_run`] resolved.
#[derive(Debug, Clone)]
pub struct DryRun {
    /// Human-readable notes (platform, Java, substituted libraries).
    pub notes: Vec<String>,
    /// The command line with the access token redacted.
    pub command: String,
}

enum Slot {
    Launching {
        job: Option<JobId>,
    },
    Running {
        game: RunningGame,
        stop: mpsc::UnboundedSender<()>,
    },
    Deleting,
}

#[derive(Default)]
struct Inner {
    active: HashMap<InstanceId, Slot>,
    logs: HashMap<InstanceId, VecDeque<LogLine>>,
}

/// Launch state, kept in the core's per-feature state slot.
#[derive(Default)]
pub(crate) struct LaunchState {
    inner: Mutex<Inner>,
}

impl LaunchState {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn activity(&self, id: &InstanceId) -> Activity {
        match self.lock().active.get(id) {
            None => Activity::Idle,
            Some(Slot::Launching { job: Some(job) }) => Activity::Launching { job: *job },
            Some(Slot::Launching { job: None }) | Some(Slot::Deleting) => Activity::Busy,
            Some(Slot::Running { game, .. }) => Activity::Running(game.clone()),
        }
    }

    /// Mark `id` as being deleted until the guard drops; refused while it is busy.
    pub(crate) fn reserve_for_delete(
        services: &CoreServices,
        id: &InstanceId,
    ) -> Result<Reservation> {
        let state = services.state::<LaunchState>();
        {
            let mut inner = state.lock();
            if inner.active.contains_key(id) {
                return Err(busy(id));
            }
            inner.active.insert(id.clone(), Slot::Deleting);
        }
        Ok(Reservation {
            state,
            id: id.clone(),
        })
    }

    pub(crate) fn push_log(&self, id: &InstanceId, line: LogLine) {
        let mut inner = self.lock();
        let buffer = inner.logs.entry(id.clone()).or_default();
        if buffer.len() >= LOG_HISTORY {
            buffer.pop_front();
        }
        buffer.push_back(line);
    }
}

fn busy(id: &InstanceId) -> Error {
    Error::Conflict(format!("instance `{id}` is already running or busy"))
}

/// Releases a `Launching`/`Deleting` slot when dropped (also when the work is cancelled).
pub(crate) struct Reservation {
    state: Arc<LaunchState>,
    id: InstanceId,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut inner = self.state.lock();
        if matches!(
            inner.active.get(&self.id),
            Some(Slot::Launching { .. } | Slot::Deleting)
        ) {
            inner.active.remove(&self.id);
        }
    }
}

#[derive(Clone)]
pub struct LaunchApi {
    services: Arc<CoreServices>,
}

impl Core {
    pub fn launch(&self) -> LaunchApi {
        LaunchApi {
            services: self.services().clone(),
        }
    }
}

impl LaunchApi {
    fn state(&self) -> Arc<LaunchState> {
        self.services.state::<LaunchState>()
    }

    /// Install what the instance needs and start it, as a [`JobKind::Launch`] job.
    /// Fails at once if the instance is already launching or running.
    pub fn play(&self, id: &InstanceId) -> Result<JobId> {
        self.play_with(id, PlayOptions::default())
    }

    pub fn play_with(&self, id: &InstanceId, options: PlayOptions) -> Result<JobId> {
        let state = self.state();
        let mut inner = state.lock();
        if inner.active.contains_key(id) {
            return Err(busy(id));
        }
        inner
            .active
            .insert(id.clone(), Slot::Launching { job: None });
        let reservation = Reservation {
            state: state.clone(),
            id: id.clone(),
        };
        let services = self.services.clone();
        let instance = id.clone();
        // The slot is registered before the job can run (we hold the lock), so a second Play
        // can't slip in and the job's own bookkeeping always finds it.
        let (job, task) = self.services.job(
            JobKind::Launch {
                instance: id.clone(),
            },
            format!("Launching {id}"),
            move |progress| async move {
                let _reservation = reservation;
                play(&services, &instance, &options, &progress).await
            },
        );
        task.detach();
        if let Some(Slot::Launching { job: slot }) = inner.active.get_mut(id) {
            *slot = Some(job);
        }
        Ok(job)
    }

    /// Stop the instance: kill a running game (SIGTERM to its process group, SIGKILL after a
    /// grace period; a second call kills at once), or cancel a launch in progress.
    pub fn kill(&self, id: &InstanceId) -> Result<()> {
        let state = self.state();
        let inner = state.lock();
        match inner.active.get(id) {
            Some(Slot::Running { stop, .. }) => {
                let _ = stop.send(());
                Ok(())
            }
            Some(Slot::Launching { job: Some(job) }) => {
                self.services.jobs.cancel(*job);
                Ok(())
            }
            _ => Err(Error::NotFound(format!("no running game for `{id}`"))),
        }
    }

    pub fn activity(&self, id: &InstanceId) -> Activity {
        self.state().activity(id)
    }

    /// Games running now.
    pub fn running(&self) -> Vec<RunningGame> {
        self.state()
            .lock()
            .active
            .values()
            .filter_map(|slot| match slot {
                Slot::Running { game, .. } => Some(game.clone()),
                _ => None,
            })
            .collect()
    }

    /// The output kept for the instance's current or last session (up to [`LOG_HISTORY`]).
    pub fn logs(&self, id: &InstanceId) -> Vec<LogLine> {
        self.state()
            .lock()
            .logs
            .get(id)
            .map(|b| b.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Resolve everything and build the command line without installing game files, touching
    /// accounts or starting anything. Version metadata is still fetched.
    pub fn dry_run(&self, id: &InstanceId, dev_offline: Option<String>) -> CoreTask<DryRun> {
        let (services, id) = (self.services.clone(), id.clone());
        self.services.task(async move {
            let (instance, settings) = load(&services, &id).await?;
            let identity = placeholder_identity(dev_offline.as_deref());
            let mut plan = plan_install(
                &services.versions(),
                instance.config.game_version.as_str(),
                &instance,
                Platform::current(),
            )
            .await?;
            plan.java_override = settings.java_path.clone();
            let notes = plan_notes(&plan);
            let installed =
                Installed::assume(&plan, &services.dirs, Installed::placeholder_java(&plan));
            let launch = build_launch(&installed, &instance, &settings, &identity)?;
            Ok(DryRun {
                notes,
                command: launch.redacted(),
            })
        })
    }
}

async fn load(
    services: &CoreServices,
    id: &InstanceId,
) -> Result<(Instance, lodestone_instance::EffectiveSettings)> {
    let instance = services.instances.get(id).await?;
    if instance.config.loader != Loader::Vanilla {
        return Err(Error::Unsupported(format!(
            "{} instances cannot be launched yet (mod loaders arrive in Phase 2)",
            instance.config.loader
        )));
    }
    let global = services.instances.load_global().await?;
    let settings = effective_settings(&global, &instance.config.settings);
    Ok((instance, settings))
}

fn plan_notes(plan: &lodestone_launch::InstallPlan) -> Vec<String> {
    let rosetta = plan.platform != Platform::current();
    let mut notes = vec![format!(
        "Runs as {:?}/{:?} with Java {}{}",
        plan.platform.os,
        plan.platform.arch,
        plan.java.major,
        if rosetta { " (Rosetta)" } else { "" }
    )];
    notes.extend(
        plan.substituted
            .iter()
            .map(|lib| format!("Substituted {lib} (known crash on this platform)")),
    );
    notes
}

/// The launch job: everything up to a running process.
async fn play(
    services: &Arc<CoreServices>,
    id: &InstanceId,
    options: &PlayOptions,
    progress: &ProgressSink,
) -> Result<()> {
    progress.stage("Preparing");
    let (instance, settings) = load(services, id).await?;
    let identity = identity_for_play(services, options.dev_offline.as_deref()).await?;

    progress.stage("Resolving version");
    let mut plan = plan_install(
        &services.versions(),
        instance.config.game_version.as_str(),
        &instance,
        Platform::current(),
    )
    .await?;
    plan.java_override = settings.java_path.clone();
    for note in plan_notes(&plan) {
        progress.message(note);
    }

    let deps = services.launch_deps();
    let installed = install(&plan, &deps, progress).await?;
    progress.message(format!(
        "Java {} ({:?}) at {}",
        installed.java.version,
        installed.java.arch,
        installed.java.java.display()
    ));

    progress.stage("Starting the game");
    let launch = build_launch(&installed, &instance, &settings, &identity)?;
    tracing::info!(instance = %id, command = %launch.redacted(), "starting the game");
    let hooks = Hooks::from_settings(&settings, &instance, &installed.java.java);
    let game = spawn(&launch, &hooks).await?;
    // No `.await` after this: once the game is registered the job is over, so cancelling
    // the job can never leave a running game behind a "cancelled" job.
    start_watching(services, id, game);
    Ok(())
}

/// Register a spawned game as running and hand it to a watcher task.
pub(crate) fn start_watching(services: &Arc<CoreServices>, id: &InstanceId, game: GameProcess) {
    let state = services.state::<LaunchState>();
    let (stop, stop_rx) = mpsc::unbounded_channel();
    {
        let mut inner = state.lock();
        inner.logs.insert(id.clone(), VecDeque::new());
        inner.active.insert(
            id.clone(),
            Slot::Running {
                game: RunningGame {
                    instance: id.clone(),
                    pid: game.id(),
                    started: SystemTime::now(),
                },
                stop,
            },
        );
        // Emitted under the lock: GameStarted precedes this game's log lines on the bus.
        services.emit(CoreEvent::GameStarted {
            instance: id.clone(),
        });
    }
    let services = services.clone();
    let id = id.clone();
    services
        .runtime
        .clone()
        .spawn(watch(services, id, game, stop_rx));
}

async fn watch(
    services: Arc<CoreServices>,
    id: InstanceId,
    mut game: GameProcess,
    mut stop: mpsc::UnboundedReceiver<()>,
) {
    let state = services.state::<LaunchState>();
    let started = std::time::Instant::now();
    if let Err(err) = services.instances.touch_last_played(&id).await {
        tracing::warn!(instance = %id, %err, "could not record the last played time");
    } else {
        services.emit(CoreEvent::InstancesChanged);
    }
    let mut logs = game.logs();
    let mut stop_open = true;
    loop {
        tokio::select! {
            line = logs.next() => match line {
                Some(line) => {
                    state.push_log(&id, line.clone());
                    services.emit(CoreEvent::Log { instance: id.clone(), line });
                }
                None => break,
            },
            request = stop.recv(), if stop_open => match request {
                Some(()) => {
                    if let Err(err) = game.kill() {
                        tracing::warn!(instance = %id, %err, "could not stop the game");
                    }
                }
                None => stop_open = false,
            },
        }
    }
    // Output has ended. `wait` escalates a pending stop to SIGKILL by itself.
    let exit = match game.wait().await {
        Ok(exit) => exit,
        Err(err) => {
            tracing::warn!(instance = %id, %err, "waiting for the game failed");
            let line = LogLine::Raw {
                stream: Stream::Stderr,
                text: format!("[Lodestone] {err}"),
            };
            state.push_log(&id, line.clone());
            services.emit(CoreEvent::Log {
                instance: id.clone(),
                line,
            });
            GameExit {
                code: None,
                signal: None,
                abnormal: true,
                crash_report: None,
                duration: started.elapsed(),
                killed: false,
            }
        }
    };
    tracing::info!(instance = %id, code = ?exit.code, signal = ?exit.signal, secs = exit.duration.as_secs_f64(), "game exited");
    let mut inner = state.lock();
    if matches!(inner.active.get(&id), Some(Slot::Running { .. })) {
        inner.active.remove(&id);
    }
    services.emit(CoreEvent::GameExited { instance: id, exit });
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::events::EventReceiver;
    use crate::testing::TestCore;
    use lodestone_launch::LaunchPlan;
    use std::collections::BTreeMap;
    use std::time::Duration;

    /// Start a shell script as if it were the game, and register it for `id`.
    fn fake_game(t: &TestCore, id: &InstanceId, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let dir = t.dir.path().join("fake");
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join(format!("{id}.sh"));
        std::fs::write(&program, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let plan = LaunchPlan::new(program, vec![], dir, BTreeMap::new(), None, vec![]);
        let services = t.core.services().clone();
        let game = futures::executor::block_on(
            t.core
                .run(async move { spawn(&plan, &Hooks::default()).await }),
        )
        .unwrap();
        start_watching(&services, id, game);
    }

    /// Events until `stop` matches (or panic after 20 s).
    fn until(rx: &mut EventReceiver, stop: impl Fn(&CoreEvent) -> bool) -> Vec<CoreEvent> {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut seen = Vec::new();
        loop {
            assert!(std::time::Instant::now() < deadline, "timed out: {seen:?}");
            let next = futures::executor::block_on(async {
                futures::future::select(
                    Box::pin(rx.recv()),
                    Box::pin(futures_timer(Duration::from_millis(200))),
                )
                .await
            });
            if let futures::future::Either::Left((Some(event), _)) = next {
                let done = stop(&event);
                seen.push(event);
                if done {
                    return seen;
                }
            }
        }
    }

    /// A timer that doesn't need a Tokio context.
    fn futures_timer(d: Duration) -> impl std::future::Future<Output = ()> {
        let (tx, rx) = futures::channel::oneshot::channel::<()>();
        std::thread::spawn(move || {
            std::thread::sleep(d);
            let _ = tx.send(());
        });
        async move {
            let _ = rx.await;
        }
    }

    fn texts(events: &[CoreEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                CoreEvent::Log { line, .. } => Some(line.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_game_streams_logs_and_reports_its_exit() {
        let t = TestCore::start();
        let id = t.seed("Streams", "1.21.1", None).id;
        let mut rx = t.core.subscribe();
        fake_game(&t, &id, "echo one\necho two\necho three >&2\nexit 3\n");
        assert!(matches!(
            t.core.launch().activity(&id),
            Activity::Running(_) | Activity::Idle
        ));
        let events = until(&mut rx, |e| matches!(e, CoreEvent::GameExited { .. }));
        assert!(matches!(&events[0], CoreEvent::GameStarted { instance } if *instance == id));
        let mut lines = texts(&events);
        lines.sort();
        assert_eq!(lines, ["one", "three", "two"]);
        let Some(CoreEvent::GameExited { exit, .. }) = events.last() else {
            unreachable!()
        };
        assert_eq!(exit.code, Some(3));
        assert!(exit.abnormal && !exit.killed);
        assert_eq!(t.core.launch().activity(&id), Activity::Idle);
        // The session's output stays available after the game ends.
        assert_eq!(t.core.launch().logs(&id).len(), 3);
    }

    #[test]
    fn stop_kills_a_running_game_and_busy_instances_refuse_play_and_delete() {
        let t = TestCore::start();
        let id = t.seed("Stops", "1.21.1", None).id;
        let mut rx = t.core.subscribe();
        fake_game(&t, &id, "echo started\nexec sleep 60\n");
        until(&mut rx, |e| matches!(e, CoreEvent::Log { .. }));

        assert!(matches!(
            t.core.launch().activity(&id),
            Activity::Running(_)
        ));
        assert_eq!(t.core.launch().running().len(), 1);
        let err = t.core.launch().play(&id).unwrap_err();
        assert_eq!(err.kind(), lodestone_types::ErrorKind::Conflict);
        let err = futures::executor::block_on(t.core.instances().delete(&id)).unwrap_err();
        assert_eq!(err.kind(), lodestone_types::ErrorKind::Conflict);

        let asked = std::time::Instant::now();
        t.core.launch().kill(&id).unwrap();
        let events = until(&mut rx, |e| matches!(e, CoreEvent::GameExited { .. }));
        let Some(CoreEvent::GameExited { exit, .. }) = events.last() else {
            unreachable!()
        };
        assert!(exit.killed && !exit.abnormal);
        // SIGTERM ends `sleep` at once; nowhere near the 60 s it would otherwise run.
        assert!(asked.elapsed() < Duration::from_secs(10));
        assert!(t.core.launch().running().is_empty());
        // Idle again: the instance can be deleted now.
        futures::executor::block_on(t.core.instances().delete(&id)).unwrap();
    }

    #[test]
    fn play_of_a_missing_instance_fails_its_job_and_frees_the_slot() {
        let t = TestCore::start();
        let id = InstanceId::new("does-not-exist");
        let mut rx = t.core.subscribe();
        let job = t.core.launch().play(&id).unwrap();
        let events = until(
            &mut rx,
            |e| matches!(e, CoreEvent::Progress(p) if p.job == job && p.kind.is_terminal()),
        );
        let Some(CoreEvent::Progress(p)) = events.last() else {
            unreachable!()
        };
        assert!(matches!(
            &p.kind,
            lodestone_types::ProgressKind::Failed {
                error: lodestone_types::ErrorKind::NotFound,
                ..
            }
        ));
        // The reservation is released when the job ends.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while t.core.launch().activity(&id) != Activity::Idle {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            t.core.job(job).unwrap().state,
            crate::JobState::Failed { .. }
        ));
    }

    #[test]
    fn cancelling_a_job_aborts_its_work() {
        let t = TestCore::start();
        let mut rx = t.core.subscribe();
        let (tx, done) = std::sync::mpsc::channel::<()>();
        let (job, task) = t.core.services().job(
            JobKind::Import,
            "slow".into(),
            move |_progress| async move {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let _keep = tx;
                Ok(())
            },
        );
        t.core.cancel(job);
        let result = futures::executor::block_on(task);
        assert!(matches!(result, Err(Error::Cancelled)));
        until(
            &mut rx,
            |e| matches!(e, CoreEvent::Progress(p) if p.kind == lodestone_types::ProgressKind::Cancelled),
        );
        assert_eq!(t.core.job(job).unwrap().state, crate::JobState::Cancelled);
        assert_eq!(
            done.recv_timeout(Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn debug_builds_play_offline_without_saving_an_account() {
        let t = TestCore::start();
        let services = t.core.services().clone();
        let identity = futures::executor::block_on(
            t.core
                .run(async move { identity_for_play(&services, None).await }),
        )
        .unwrap();
        if cfg!(debug_assertions) {
            assert_eq!(identity.kind, lodestone_types::AccountKind::DevOffline);
            assert_eq!(identity.profile.name, crate::accounts::DEV_OFFLINE_NAME);
            assert!(!t.dir.path().join("accounts.toml").exists());
        }
    }
}
