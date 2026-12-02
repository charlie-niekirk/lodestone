//! Progress reporting from core work to the UI / CLI.
//!
//! Core functions take a [`ProgressSink`] and emit [`ProgressEvent`]s;
//! `lodestone-core` routes them onto its event bus. No async runtime here.

use crate::{ErrorKind, InstanceId, JobId};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// What a job is doing, for grouping in the downloads popover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum JobKind {
    InstallVersion { instance: Option<InstanceId> },
    InstallLoader { instance: Option<InstanceId> },
    InstallContent { instance: InstanceId },
    DownloadJava,
    Launch { instance: InstanceId },
    SignIn,
    Import,
    Export,
    Other { label: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProgressKind {
    Started {
        kind: JobKind,
        title: String,
    },
    /// A named phase ("Downloading libraries"). Resets item/byte counters in the UI.
    Stage {
        name: String,
    },
    /// Byte progress for the current stage; `total` is `None` when unknown.
    Bytes {
        done: u64,
        total: Option<u64>,
    },
    /// Item progress for the current stage (files, mods, ...).
    Items {
        done: u64,
        total: u64,
    },
    /// Free-form, human-readable detail line.
    Message {
        text: String,
    },
    /// Non-fatal problem worth surfacing.
    Warning {
        text: String,
    },
    Finished,
    Failed {
        error: ErrorKind,
        message: String,
    },
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub job: JobId,
    pub kind: ProgressKind,
}

impl ProgressKind {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ProgressKind::Finished | ProgressKind::Failed { .. } | ProgressKind::Cancelled
        )
    }
}

type Emit = dyn Fn(ProgressEvent) + Send + Sync;

/// Cheap, cloneable handle that reports progress for one job.
/// Emitting never blocks and never fails.
#[derive(Clone)]
pub struct ProgressSink {
    job: JobId,
    emit: Arc<Emit>,
}

impl std::fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressSink")
            .field("job", &self.job)
            .finish()
    }
}

impl ProgressSink {
    pub fn new(job: JobId, emit: impl Fn(ProgressEvent) + Send + Sync + 'static) -> Self {
        Self {
            job,
            emit: Arc::new(emit),
        }
    }

    /// A sink that drops everything (tests, fire-and-forget work).
    pub fn noop() -> Self {
        Self::new(JobId(0), |_| {})
    }

    pub fn job(&self) -> JobId {
        self.job
    }

    pub fn emit(&self, kind: ProgressKind) {
        (self.emit)(ProgressEvent {
            job: self.job,
            kind,
        });
    }

    pub fn stage(&self, name: impl Into<String>) {
        self.emit(ProgressKind::Stage { name: name.into() });
    }

    pub fn bytes(&self, done: u64, total: Option<u64>) {
        self.emit(ProgressKind::Bytes { done, total });
    }

    pub fn items(&self, done: u64, total: u64) {
        self.emit(ProgressKind::Items { done, total });
    }

    pub fn message(&self, text: impl Into<String>) {
        self.emit(ProgressKind::Message { text: text.into() });
    }

    pub fn warning(&self, text: impl Into<String>) {
        self.emit(ProgressKind::Warning { text: text.into() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn sink_forwards_events() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let sink = ProgressSink::new(JobId(7), move |e| s2.lock().unwrap().push(e));
        sink.stage("Downloading");
        sink.items(1, 3);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].job, JobId(7));
        assert!(matches!(
            seen[1].kind,
            ProgressKind::Items { done: 1, total: 3 }
        ));
    }

    #[test]
    fn terminal_kinds() {
        assert!(ProgressKind::Finished.is_terminal());
        assert!(!ProgressKind::Stage { name: "x".into() }.is_terminal());
    }
}
