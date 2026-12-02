//! The event bus: everything the UI (or CLI) reacts to arrives as a [`CoreEvent`].

use lodestone_launch::{GameExit, LogLine};
use lodestone_types::{InstanceId, ProgressEvent};
use tokio::sync::broadcast;

/// Events are buffered per receiver up to this many; a receiver that falls further behind
/// gets [`CoreEvent::Lagged`] and should resynchronise from snapshots.
pub const EVENT_CAPACITY: usize = 16 * 1024;

/// Something happened in the core.
///
/// `#[non_exhaustive]`: later features add variants (one line each). Match with a `_` arm.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum CoreEvent {
    /// Job progress. Byte/item ticks are coalesced to at most ~30 per second per job;
    /// `Started`, `Stage`, `Message`, `Warning` and terminal events are never dropped.
    Progress(ProgressEvent),
    /// Instances were created, edited or deleted: reload the list.
    InstancesChanged,
    /// Accounts were added, removed or switched.
    AccountsChanged,
    /// One line of a running game's output (the access token is already redacted).
    Log {
        instance: InstanceId,
        line: LogLine,
    },
    /// The game process started (its install job finishes right after).
    GameStarted { instance: InstanceId },
    /// The game process ended.
    GameExited {
        instance: InstanceId,
        exit: GameExit,
    },
    /// This receiver fell behind and `missed` events were dropped. Reload snapshots
    /// (`instances().list()`, `jobs()`, `launch().logs(..)`).
    Lagged { missed: u64 },
}

/// Sending half, shared by every service.
#[derive(Debug, Clone)]
pub(crate) struct EventBus {
    tx: broadcast::Sender<CoreEvent>,
}

impl EventBus {
    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(EVENT_CAPACITY);
        Self { tx }
    }

    /// Never blocks; dropped when nobody listens.
    pub(crate) fn emit(&self, event: CoreEvent) {
        let _ = self.tx.send(event);
    }

    pub(crate) fn subscribe(&self) -> EventReceiver {
        EventReceiver {
            rx: self.tx.subscribe(),
        }
    }
}

/// Receives [`CoreEvent`]s emitted after it was created. Works on any executor.
#[derive(Debug)]
pub struct EventReceiver {
    rx: broadcast::Receiver<CoreEvent>,
}

impl EventReceiver {
    /// The next event; `None` once the core has shut down.
    pub async fn recv(&mut self) -> Option<CoreEvent> {
        match self.rx.recv().await {
            Ok(event) => Some(event),
            Err(broadcast::error::RecvError::Lagged(missed)) => Some(CoreEvent::Lagged { missed }),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }

    /// The next event if one is queued (never waits).
    pub fn try_recv(&mut self) -> Option<CoreEvent> {
        match self.rx.try_recv() {
            Ok(event) => Some(event),
            Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                Some(CoreEvent::Lagged { missed })
            }
            Err(_) => None,
        }
    }
}
