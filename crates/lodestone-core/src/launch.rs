//! `core.launch()`: Play (install + start as one job), running games, logs and Stop.
//!
//! Play is a [`JobKind::Launch`] job: resolve → install (downloads, natives, Java) → spawn.
//! Once the process exists it is registered as running, [`CoreEvent::GameStarted`] is emitted
//! and the job finishes. A watcher task then owns the [`GameProcess`]: it streams
//! [`CoreEvent::Log`] lines (also kept in a ring buffer, [`LaunchApi::logs`]), forwards Stop
//! requests (SIGTERM, then SIGKILL after [`KILL_GRACE`] even if the game keeps its output
//! open), and emits [`CoreEvent::GameExited`].
//!
//! Games do not outlive the launcher: dropping the core SIGKILLs any game still running, so
//! a front end that quits should first call [`LaunchApi::stop_all_and_wait`], which gives
//! every game the [`KILL_GRACE`] period to save and exit.

use crate::Core;
use crate::accounts::{identity_for_play, placeholder_identity};
use crate::events::CoreEvent;
use crate::services::CoreServices;
use crate::task::CoreTask;
use futures::StreamExt;
use lodestone_instance::{Instance, effective_settings};
use lodestone_launch::{
    GameExit, GameProcess, Hooks, Installed, KILL_GRACE, LogLine, Stream, build_launch, install,
    plan_install, spawn,
};
use lodestone_types::{Error, InstanceId, JobId, JobKind, Loader, Platform, ProgressSink, Result};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc;

/// Lines of output kept per instance (the current or last session).
pub const LOG_HISTORY: usize = 50_000;

/// Finished sessions whose output is kept (besides running games'); the least recently
/// started or read are dropped first.
pub const KEPT_SESSION_LOGS: usize = 8;

/// After SIGKILL, how long the watcher keeps reading output before it stops waiting for the
/// pipes to close (a process outside the game's group may hold them).
const FORCED_DRAIN: Duration = Duration::from_secs(2);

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

/// What [`LaunchApi::subscribe_with_snapshot`] copied.
#[derive(Debug, Clone, Default)]
pub struct LaunchSnapshot {
    /// Instances that are not idle.
    pub activity: HashMap<InstanceId, Activity>,
    /// Every kept session log.
    pub logs: HashMap<InstanceId, Vec<LogLine>>,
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
        /// A stop was already requested (a further request force-kills).
        stopping: bool,
    },
    Deleting,
}

#[derive(Default)]
struct Inner {
    active: HashMap<InstanceId, Slot>,
    logs: HashMap<InstanceId, VecDeque<LogLine>>,
    /// Instances with logs, least recently started/read first.
    log_order: VecDeque<InstanceId>,
}

impl Inner {
    fn touch_logs(&mut self, id: &InstanceId) {
        self.log_order.retain(|other| other != id);
        self.log_order.push_back(id.clone());
    }

    /// Keep running games' logs and at most [`KEPT_SESSION_LOGS`] others.
    fn prune_logs(&mut self) {
        let is_running = |inner: &Inner, id: &InstanceId| {
            matches!(inner.active.get(id), Some(Slot::Running { .. }))
        };
        let mut idle = self
            .log_order
            .iter()
            .filter(|id| !is_running(self, id))
            .count();
        let mut ix = 0;
        while idle > KEPT_SESSION_LOGS && ix < self.log_order.len() {
            if is_running(self, &self.log_order[ix]) {
                ix += 1;
                continue;
            }
            if let Some(id) = self.log_order.remove(ix) {
                self.logs.remove(&id);
            }
            idle -= 1;
        }
    }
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
        activity_of(&self.lock(), id)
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

    /// Keep a line of the game's output and announce it, atomically with respect to
    /// [`LaunchApi::subscribe_with_snapshot`]: a line is either in a snapshot or delivered to
    /// the receiver taken with it, never both or neither.
    pub(crate) fn record_log(&self, services: &CoreServices, id: &InstanceId, line: LogLine) {
        let mut inner = self.lock();
        Self::push_locked(&mut inner, id, line.clone());
        services.emit(CoreEvent::Log {
            instance: id.clone(),
            line,
        });
    }

    #[cfg(test)]
    pub(crate) fn push_log(&self, id: &InstanceId, line: LogLine) {
        Self::push_locked(&mut self.lock(), id, line);
    }

    fn push_locked(inner: &mut Inner, id: &InstanceId, line: LogLine) {
        if !inner.logs.contains_key(id) {
            inner.logs.insert(id.clone(), VecDeque::new());
            inner.touch_logs(id);
            inner.prune_logs();
        }
        let Some(buffer) = inner.logs.get_mut(id) else {
            return;
        };
        if buffer.len() >= LOG_HISTORY {
            buffer.pop_front();
        }
        buffer.push_back(line);
    }

    /// Drop the instance's kept output (it was deleted).
    pub(crate) fn forget_logs(&self, id: &InstanceId) {
        let mut inner = self.lock();
        inner.logs.remove(id);
        inner.log_order.retain(|other| other != id);
    }
}

fn activity_of(inner: &Inner, id: &InstanceId) -> Activity {
    match inner.active.get(id) {
        None => Activity::Idle,
        Some(Slot::Launching { job: Some(job) }) => Activity::Launching { job: *job },
        Some(Slot::Launching { job: None }) | Some(Slot::Deleting) => Activity::Busy,
        Some(Slot::Running { game, .. }) => Activity::Running(game.clone()),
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

    /// Stop the instance: kill a running game (SIGTERM to its process group, SIGKILL after
    /// [`KILL_GRACE`]; a second call kills at once — "Force stop"), or cancel a launch in
    /// progress.
    pub fn kill(&self, id: &InstanceId) -> Result<()> {
        let state = self.state();
        let mut inner = state.lock();
        match inner.active.get_mut(id) {
            Some(Slot::Running { stop, stopping, .. }) => {
                *stopping = true;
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

    /// Subscribe to the core's events and, atomically with that, copy what the launch side
    /// knows: every instance that is not idle and every kept session log. Every log line,
    /// `GameStarted` and `GameExited` is either reflected in the snapshot or delivered to the
    /// receiver, exactly once — use it to recover after [`CoreEvent::Lagged`].
    pub fn subscribe_with_snapshot(&self) -> (crate::EventReceiver, LaunchSnapshot) {
        let state = self.state();
        let inner = state.lock();
        let events = self.services.events.subscribe();
        let activity = inner
            .active
            .keys()
            .map(|id| (id.clone(), activity_of(&inner, id)))
            .collect();
        let logs = inner
            .logs
            .iter()
            .map(|(id, lines)| (id.clone(), lines.iter().cloned().collect()))
            .collect();
        (events, LaunchSnapshot { activity, logs })
    }

    /// Stop every running game and cancel every launch in progress. Returns how many there
    /// were. Games already asked to stop are left to finish stopping (not force-killed).
    pub fn stop_all(&self) -> usize {
        let state = self.state();
        let mut inner = state.lock();
        let mut stopped = 0;
        for slot in inner.active.values_mut() {
            match slot {
                Slot::Running { stop, stopping, .. } => {
                    if !*stopping {
                        *stopping = true;
                        let _ = stop.send(());
                    }
                    stopped += 1;
                }
                Slot::Launching { job: Some(job) } => {
                    self.services.jobs.cancel(*job);
                    stopped += 1;
                }
                _ => {}
            }
        }
        stopped
    }

    /// [`stop_all`](Self::stop_all), then wait until no game is running or launching: each
    /// game gets [`KILL_GRACE`] to exit before it is killed. For quitting. Gives up (with an
    /// error) if something is still running well after that.
    pub fn stop_all_and_wait(&self) -> CoreTask<()> {
        let api = self.clone();
        self.services.mutation(async move {
            api.stop_all();
            let give_up = Instant::now() + KILL_GRACE + FORCED_DRAIN + Duration::from_secs(5);
            loop {
                let busy = api.state().lock().active.values().any(|slot| {
                    matches!(
                        slot,
                        Slot::Running { .. } | Slot::Launching { job: Some(_) }
                    )
                });
                if !busy {
                    return Ok(());
                }
                if Instant::now() >= give_up {
                    return Err(Error::Process("some games did not stop".into()));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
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

    /// The output kept for the instance's current or last session (up to [`LOG_HISTORY`]
    /// lines; the last [`KEPT_SESSION_LOGS`] finished sessions are kept).
    pub fn logs(&self, id: &InstanceId) -> Vec<LogLine> {
        let state = self.state();
        let mut inner = state.lock();
        let lines = inner
            .logs
            .get(id)
            .map(|b| b.iter().cloned().collect())
            .unwrap_or_default();
        if inner.logs.contains_key(id) {
            inner.touch_logs(id);
        }
        lines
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
        inner.touch_logs(id);
        inner.active.insert(
            id.clone(),
            Slot::Running {
                game: RunningGame {
                    instance: id.clone(),
                    pid: game.id(),
                    started: SystemTime::now(),
                },
                stop,
                stopping: false,
            },
        );
        inner.prune_logs();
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
    // When a stop was requested (SIGTERM) and when the game was force-killed (SIGKILL).
    // The output stream only ends when the game closes its pipes, so a game that ignores
    // SIGTERM must be escalated here, not only in `wait`.
    let mut terminated: Option<tokio::time::Instant> = None;
    let mut forced: Option<tokio::time::Instant> = None;
    loop {
        let deadline = match (terminated, forced) {
            (_, Some(at)) => Some(at + FORCED_DRAIN),
            (Some(at), None) => Some(at + KILL_GRACE),
            (None, None) => None,
        };
        let timer = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            line = logs.next() => match line {
                Some(line) => state.record_log(&services, &id, line),
                None => break,
            },
            request = stop.recv(), if stop_open => match request {
                Some(()) => {
                    // The first request sends SIGTERM, any later one SIGKILL ("Force stop").
                    if let Err(err) = game.kill() {
                        tracing::warn!(instance = %id, %err, "could not stop the game");
                    }
                    let now = tokio::time::Instant::now();
                    if terminated.is_none() {
                        terminated = Some(now);
                    } else if forced.is_none() {
                        forced = Some(now);
                    }
                }
                None => stop_open = false,
            },
            () = timer => {
                if forced.is_some() {
                    tracing::warn!(instance = %id, "the game's output is still open after it was killed; not waiting for it");
                    break;
                }
                tracing::warn!(instance = %id, "the game did not stop after SIGTERM; killing it");
                // Second `kill` = SIGKILL to the whole group.
                if let Err(err) = game.kill() {
                    tracing::warn!(instance = %id, %err, "could not kill the game");
                }
                forced = Some(tokio::time::Instant::now());
            }
        }
    }
    drop(logs);
    // Output has ended (or was abandoned after SIGKILL). `wait` reaps the game, drains what
    // is left of its output and escalates a pending stop to SIGKILL by itself.
    let exit = match game.wait().await {
        Ok(exit) => exit,
        Err(err) => {
            tracing::warn!(instance = %id, %err, "waiting for the game failed");
            let line = LogLine::Raw {
                stream: Stream::Stderr,
                text: format!("[Lodestone] {err}"),
            };
            state.record_log(&services, &id, line);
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
    use std::time::Duration;

    fn fake_game(t: &TestCore, id: &InstanceId, body: &str) {
        t.fake_game(id, body);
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

    use crate::testing::STUBBORN_GAME as STUBBORN;

    #[test]
    fn a_game_that_ignores_sigterm_is_killed_after_the_grace_period() {
        let t = TestCore::start();
        let id = t.seed("Stubborn", "1.21.1", None).id;
        let mut rx = t.core.subscribe();
        fake_game(&t, &id, STUBBORN);
        until(&mut rx, |e| matches!(e, CoreEvent::Log { .. }));

        let asked = std::time::Instant::now();
        t.core.launch().kill(&id).unwrap();
        // Quitting meanwhile must not cut the grace period short (it is not a second Stop).
        assert_eq!(t.core.launch().stop_all(), 1);
        let events = until(&mut rx, |e| matches!(e, CoreEvent::GameExited { .. }));
        let Some(CoreEvent::GameExited { exit, .. }) = events.last() else {
            unreachable!()
        };
        assert!(exit.killed && !exit.abnormal, "{exit:?}");
        let took = asked.elapsed();
        assert!(
            took >= KILL_GRACE,
            "killed before the grace period: {took:?}"
        );
        assert!(took < KILL_GRACE + Duration::from_secs(5), "{took:?}");
        assert_eq!(t.core.launch().activity(&id), Activity::Idle);
    }

    #[test]
    fn a_second_stop_force_kills_at_once() {
        let t = TestCore::start();
        let id = t.seed("Forced", "1.21.1", None).id;
        let mut rx = t.core.subscribe();
        fake_game(&t, &id, STUBBORN);
        until(&mut rx, |e| matches!(e, CoreEvent::Log { .. }));

        let asked = std::time::Instant::now();
        t.core.launch().kill(&id).unwrap();
        t.core.launch().kill(&id).unwrap();
        until(&mut rx, |e| matches!(e, CoreEvent::GameExited { .. }));
        assert!(asked.elapsed() < KILL_GRACE, "{:?}", asked.elapsed());
    }

    #[test]
    fn stop_all_and_wait_stops_every_game() {
        let t = TestCore::start();
        let a = t.seed("A", "1.21.1", None).id;
        let b = t.seed("B", "1.21.1", None).id;
        let mut rx = t.core.subscribe();
        fake_game(&t, &a, "echo a\nexec sleep 60\n");
        fake_game(&t, &b, STUBBORN);
        until(&mut rx, |e| matches!(e, CoreEvent::Log { .. }));
        assert_eq!(t.core.launch().running().len(), 2);

        futures::executor::block_on(t.core.launch().stop_all_and_wait()).unwrap();
        assert!(t.core.launch().running().is_empty());
        assert_eq!(t.core.launch().stop_all(), 0);
    }

    #[test]
    fn a_snapshot_and_its_receiver_see_every_line_exactly_once() {
        let t = TestCore::start();
        let id = t.seed("Chatty", "1.21.1", None).id;
        let mut first = t.core.subscribe();
        fake_game(
            &t,
            &id,
            "i=0\nwhile [ $i -lt 3000 ]; do i=$((i+1)); echo $i; done\n",
        );
        // Take the snapshot while the game is still writing.
        until(&mut first, |e| matches!(e, CoreEvent::Log { .. }));
        let (mut rx, snapshot) = t.core.launch().subscribe_with_snapshot();
        drop(first);
        let mut lines: Vec<String> = snapshot
            .logs
            .get(&id)
            .map(|l| l.iter().map(|l| l.text().to_owned()).collect())
            .unwrap_or_default();
        let events = until(&mut rx, |e| matches!(e, CoreEvent::GameExited { .. }));
        lines.extend(texts(&events));
        let want: Vec<String> = (1..=3000).map(|n| n.to_string()).collect();
        assert_eq!(lines.len(), want.len(), "duplicated or missed lines");
        assert_eq!(lines, want);
    }

    #[test]
    fn kept_logs_are_bounded_and_dropped_with_their_instance() {
        let t = TestCore::start();
        let state = t.core.services().state::<LaunchState>();
        let line = |text: &str| LogLine::Raw {
            stream: Stream::Stdout,
            text: text.into(),
        };
        let ids: Vec<InstanceId> = (0..KEPT_SESSION_LOGS + 3)
            .map(|n| InstanceId::new(format!("old-{n}")))
            .collect();
        for id in &ids {
            state.push_log(id, line("hello"));
        }
        // The three oldest went; reading a session's logs keeps it longer.
        assert!(t.core.launch().logs(&ids[2]).is_empty());
        assert_eq!(t.core.launch().logs(&ids[3]).len(), 1);
        state.push_log(&InstanceId::new("newest"), line("hi"));
        let kept = ids
            .iter()
            .filter(|id| !t.core.launch().logs(id).is_empty())
            .count();
        assert_eq!(kept, KEPT_SESSION_LOGS - 1);
        assert_eq!(t.core.launch().logs(&ids[3]).len(), 1, "recently read");
        assert!(t.core.launch().logs(&ids[4]).is_empty(), "oldest dropped");

        let seeded = t.seed("Gone", "1.21.1", None).id;
        state.push_log(&seeded, line("bye"));
        futures::executor::block_on(t.core.instances().delete(&seeded)).unwrap();
        assert!(t.core.launch().logs(&seeded).is_empty());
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
