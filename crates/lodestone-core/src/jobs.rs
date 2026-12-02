//! The job registry: long-running work with progress, shown in the downloads popover.

use crate::events::{CoreEvent, EventBus};
use crate::task::{CoreTask, join_error};
use lodestone_types::{
    Error, ErrorKind, JobId, JobKind, ProgressEvent, ProgressKind, ProgressSink, Result,
};
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;

/// Byte/item ticks per job are forwarded at most this often (≈ 30 Hz).
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(33);
/// Finished jobs kept for [`Core::jobs`](crate::Core::jobs).
pub const RECENT_JOBS: usize = 30;

/// Where a job is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum JobState {
    Running,
    Finished,
    Failed { error: ErrorKind, message: String },
    Cancelled,
}

impl JobState {
    pub fn is_running(&self) -> bool {
        matches!(self, JobState::Running)
    }
}

/// A job as the downloads popover shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct JobSnapshot {
    pub id: JobId,
    pub kind: JobKind,
    pub title: String,
    /// The current stage ("Downloading assets").
    pub stage: Option<String>,
    /// Bytes done / total in the current stage.
    pub bytes: Option<(u64, Option<u64>)>,
    /// Items done / total in the current stage.
    pub items: Option<(u64, u64)>,
    /// The latest detail line.
    pub message: Option<String>,
    pub warnings: Vec<String>,
    pub state: JobState,
    pub started: SystemTime,
    pub finished: Option<SystemTime>,
}

impl JobSnapshot {
    fn new(id: JobId, kind: JobKind, title: String) -> Self {
        Self {
            id,
            kind,
            title,
            stage: None,
            bytes: None,
            items: None,
            message: None,
            warnings: Vec::new(),
            state: JobState::Running,
            started: SystemTime::now(),
            finished: None,
        }
    }

    /// Progress through the current stage, `0.0..=1.0`: bytes when their total is known,
    /// otherwise items. `None` while indeterminate.
    pub fn fraction(&self) -> Option<f32> {
        if let Some((done, Some(total))) = self.bytes
            && total > 0
        {
            return Some((done as f64 / total as f64).clamp(0.0, 1.0) as f32);
        }
        match self.items {
            Some((done, total)) if total > 0 => {
                Some((done as f64 / total as f64).clamp(0.0, 1.0) as f32)
            }
            _ => None,
        }
    }

    /// Apply one progress event (the same rules the UI uses to mirror a job from events).
    pub fn apply(&mut self, kind: &ProgressKind) {
        match kind {
            ProgressKind::Started { kind, title } => {
                self.kind = kind.clone();
                self.title = title.clone();
            }
            ProgressKind::Stage { name } => {
                self.stage = Some(name.clone());
                self.bytes = None;
                self.items = None;
                self.message = None;
            }
            ProgressKind::Bytes { done, total } => self.bytes = Some((*done, *total)),
            ProgressKind::Items { done, total } => self.items = Some((*done, *total)),
            ProgressKind::Message { text } => self.message = Some(text.clone()),
            ProgressKind::Warning { text } => self.warnings.push(text.clone()),
            ProgressKind::Finished => self.state = JobState::Finished,
            ProgressKind::Failed { error, message } => {
                self.state = JobState::Failed {
                    error: *error,
                    message: message.clone(),
                }
            }
            ProgressKind::Cancelled => self.state = JobState::Cancelled,
            _ => {}
        }
        if kind.is_terminal() && self.finished.is_none() {
            self.finished = Some(SystemTime::now());
        }
    }

    /// A snapshot built from a `Started` event (UI mirrors).
    pub fn started(id: JobId, kind: JobKind, title: String) -> Self {
        Self::new(id, kind, title)
    }
}

struct Entry {
    snapshot: JobSnapshot,
    abort: Option<AbortHandle>,
    cancel_requested: bool,
    last_tick: Option<Instant>,
    dirty_bytes: bool,
    dirty_items: bool,
}

#[derive(Default)]
struct Jobs {
    entries: BTreeMap<JobId, Entry>,
    finished: VecDeque<JobId>,
}

/// Tracks every job, coalesces their progress and forwards it to the bus.
pub(crate) struct JobRegistry {
    next: AtomicU64,
    jobs: Mutex<Jobs>,
    bus: EventBus,
}

impl JobRegistry {
    pub(crate) fn new(bus: EventBus) -> Self {
        Self {
            next: AtomicU64::new(1),
            jobs: Mutex::default(),
            bus,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit(&self, job: JobId, kind: ProgressKind) {
        self.bus
            .emit(CoreEvent::Progress(ProgressEvent { job, kind }));
    }

    /// Register a running job and announce it.
    pub(crate) fn create(&self, kind: JobKind, title: String) -> JobId {
        let id = JobId(self.next.fetch_add(1, Ordering::Relaxed));
        let mut jobs = self.lock();
        jobs.entries.insert(
            id,
            Entry {
                snapshot: JobSnapshot::new(id, kind.clone(), title.clone()),
                abort: None,
                cancel_requested: false,
                last_tick: None,
                dirty_bytes: false,
                dirty_items: false,
            },
        );
        // Emitted under the lock so a job's events are ordered on the bus.
        self.emit(id, ProgressKind::Started { kind, title });
        id
    }

    /// Record a progress event and forward it, coalescing byte/item ticks.
    pub(crate) fn progress(&self, event: ProgressEvent) {
        let mut jobs = self.lock();
        let Some(entry) = jobs.entries.get_mut(&event.job) else {
            return;
        };
        // A job's own terminal event goes through `finish`; ignore stray ones (and anything
        // a detached helper reports after the job ended).
        if !entry.snapshot.state.is_running() || event.kind.is_terminal() {
            return;
        }
        entry.snapshot.apply(&event.kind);
        match &event.kind {
            ProgressKind::Bytes { done, total } => {
                entry.dirty_bytes = true;
                let complete = total.is_some_and(|t| *done >= t);
                self.tick(event.job, entry, complete);
            }
            ProgressKind::Items { done, total } => {
                entry.dirty_items = true;
                self.tick(event.job, entry, done >= total);
            }
            ProgressKind::Stage { .. } => {
                entry.dirty_bytes = false;
                entry.dirty_items = false;
                entry.last_tick = None;
                self.emit(event.job, event.kind);
            }
            _ => self.emit(event.job, event.kind),
        }
    }

    /// Forward the latest byte/item counters if the interval has passed (or `force`).
    fn tick(&self, job: JobId, entry: &mut Entry, force: bool) {
        let due = entry
            .last_tick
            .is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL);
        if !(due || force) {
            return;
        }
        self.flush(job, entry);
        entry.last_tick = Some(Instant::now());
    }

    fn flush(&self, job: JobId, entry: &mut Entry) {
        if std::mem::take(&mut entry.dirty_bytes)
            && let Some((done, total)) = entry.snapshot.bytes
        {
            self.emit(job, ProgressKind::Bytes { done, total });
        }
        if std::mem::take(&mut entry.dirty_items)
            && let Some((done, total)) = entry.snapshot.items
        {
            self.emit(job, ProgressKind::Items { done, total });
        }
    }

    /// Mark a job finished/failed/cancelled (once) and announce it.
    pub(crate) fn finish(&self, job: JobId, outcome: std::result::Result<(), &Error>) {
        let kind = match outcome {
            Ok(()) => ProgressKind::Finished,
            Err(Error::Cancelled) => ProgressKind::Cancelled,
            Err(e) => ProgressKind::Failed {
                error: e.kind(),
                message: e.to_string(),
            },
        };
        let mut jobs = self.lock();
        let Some(entry) = jobs.entries.get_mut(&job) else {
            return;
        };
        if !entry.snapshot.state.is_running() {
            return;
        }
        self.flush(job, entry);
        entry.snapshot.apply(&kind);
        entry.abort = None;
        self.emit(job, kind);
        jobs.finished.push_back(job);
        while jobs.finished.len() > RECENT_JOBS {
            if let Some(old) = jobs.finished.pop_front() {
                jobs.entries.remove(&old);
            }
        }
    }

    fn set_abort(&self, job: JobId, abort: AbortHandle) {
        let mut jobs = self.lock();
        if let Some(entry) = jobs.entries.get_mut(&job)
            && entry.snapshot.state.is_running()
        {
            if entry.cancel_requested {
                abort.abort();
            }
            entry.abort = Some(abort);
        }
    }

    /// Cancel a running job. Unknown or finished jobs are ignored.
    pub(crate) fn cancel(&self, job: JobId) {
        let mut jobs = self.lock();
        if let Some(entry) = jobs.entries.get_mut(&job)
            && entry.snapshot.state.is_running()
        {
            entry.cancel_requested = true;
            if let Some(abort) = &entry.abort {
                abort.abort();
            }
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<JobSnapshot> {
        self.lock()
            .entries
            .values()
            .map(|e| e.snapshot.clone())
            .collect()
    }

    pub(crate) fn get(&self, job: JobId) -> Option<JobSnapshot> {
        self.lock().entries.get(&job).map(|e| e.snapshot.clone())
    }

    /// Run `work` as a job on `runtime`. The returned task resolves with its result; dropping
    /// the task does **not** cancel the job (use [`cancel`](Self::cancel)).
    pub(crate) fn spawn<T, F, Fut>(
        self: &Arc<Self>,
        runtime: &Handle,
        kind: JobKind,
        title: String,
        work: F,
    ) -> (JobId, CoreTask<T>)
    where
        T: Send + 'static,
        F: FnOnce(ProgressSink) -> Fut,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        let id = self.create(kind, title);
        let registry = Arc::clone(self);
        let sink = ProgressSink::new(id, move |event| registry.progress(event));
        let handle = runtime.spawn(work(sink));
        self.set_abort(id, handle.abort_handle());
        let (tx, rx) = oneshot::channel();
        let registry = Arc::clone(self);
        runtime.spawn(async move {
            let result = handle.await.unwrap_or_else(|e| Err(join_error(e)));
            if let Err(e) = &result
                && !matches!(e, Error::Cancelled)
            {
                tracing::warn!(job = %id, error = %e, "job failed");
            }
            registry.finish(id, result.as_ref().map(|_| ()));
            let _ = tx.send(result);
        });
        (id, CoreTask::job(rx))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn drain(rx: &mut crate::events::EventReceiver) -> Vec<ProgressKind> {
        let mut out = Vec::new();
        while let Some(event) = rx.try_recv() {
            if let CoreEvent::Progress(p) = event {
                out.push(p.kind);
            }
        }
        out
    }

    #[test]
    fn byte_ticks_are_coalesced_but_stages_and_completion_are_not() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let jobs = JobRegistry::new(bus);
        let id = jobs.create(JobKind::DownloadJava, "Java".into());
        let sink = |kind| jobs.progress(ProgressEvent { job: id, kind });

        sink(ProgressKind::Stage {
            name: "Downloading".into(),
        });
        for done in 0..10_000u64 {
            sink(ProgressKind::Bytes {
                done,
                total: Some(10_000),
            });
        }
        sink(ProgressKind::Bytes {
            done: 10_000,
            total: Some(10_000),
        });
        let events = drain(&mut rx);
        let ticks = events
            .iter()
            .filter(|k| matches!(k, ProgressKind::Bytes { .. }))
            .count();
        // A tight loop takes far less than a second: a handful of ticks, not 10 001.
        assert!(ticks < 50, "{ticks} byte events forwarded");
        assert!(matches!(events[0], ProgressKind::Started { .. }));
        assert!(matches!(events[1], ProgressKind::Stage { .. }));
        // The completed count always gets through.
        assert_eq!(
            events.last(),
            Some(&ProgressKind::Bytes {
                done: 10_000,
                total: Some(10_000)
            })
        );
        assert_eq!(jobs.get(id).unwrap().fraction(), Some(1.0));
    }

    #[test]
    fn finishing_flushes_pending_ticks_and_happens_once() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let jobs = JobRegistry::new(bus);
        let id = jobs.create(JobKind::DownloadJava, "Java".into());
        let tick = |done| {
            jobs.progress(ProgressEvent {
                job: id,
                kind: ProgressKind::Items { done, total: 10 },
            })
        };
        tick(1);
        tick(2); // within the interval: held back
        jobs.finish(id, Ok(()));
        jobs.finish(id, Err(&Error::Cancelled));
        // Progress after the end is ignored.
        tick(3);
        let events = drain(&mut rx);
        assert_eq!(
            events,
            vec![
                ProgressKind::Started {
                    kind: JobKind::DownloadJava,
                    title: "Java".into()
                },
                ProgressKind::Items { done: 1, total: 10 },
                ProgressKind::Items { done: 2, total: 10 },
                ProgressKind::Finished,
            ]
        );
        assert_eq!(jobs.get(id).unwrap().state, JobState::Finished);
    }

    #[test]
    fn only_recent_finished_jobs_are_kept() {
        let jobs = JobRegistry::new(EventBus::new());
        let running = jobs.create(JobKind::Import, "running".into());
        for i in 0..RECENT_JOBS + 5 {
            let id = jobs.create(JobKind::Import, format!("{i}"));
            jobs.finish(id, Ok(()));
        }
        let all = jobs.snapshot();
        assert_eq!(all.len(), RECENT_JOBS + 1);
        assert!(all.iter().any(|j| j.id == running));
    }
}
