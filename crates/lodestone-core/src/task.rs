//! [`CoreTask`]: the executor-agnostic handle to work running on the core runtime.

use lodestone_types::{Error, Result};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// The result of work running on the core's Tokio runtime.
///
/// Await it from any executor (GPUI's `cx.spawn`, `futures::executor::block_on`, Tokio).
/// Dropping a task returned by [`Core::run`](crate::Core::run) or a read-only API method
/// cancels the work; [`detach`](Self::detach) lets it finish unobserved. Changes (create,
/// rename, delete, settings, accounts...) always run to completion: dropping their task only
/// drops the result. Tasks that belong to a job (see [`Core::jobs`](crate::Core::jobs)) are
/// cancelled through the job instead.
#[must_use = "dropping a CoreTask may cancel it; call .detach() to let it run"]
pub struct CoreTask<T> {
    state: State<T>,
}

enum State<T> {
    /// Aborted when dropped.
    Spawned(JoinHandle<Result<T>>),
    /// Runs to completion even when dropped.
    Uncancellable(JoinHandle<Result<T>>),
    Job(oneshot::Receiver<Result<T>>),
    Ready(Option<Result<T>>),
    Detached,
}

impl<T> std::fmt::Debug for CoreTask<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreTask").finish_non_exhaustive()
    }
}

impl<T> CoreTask<T> {
    pub(crate) fn spawned(handle: JoinHandle<Result<T>>) -> Self {
        Self {
            state: State::Spawned(handle),
        }
    }

    pub(crate) fn uncancellable(handle: JoinHandle<Result<T>>) -> Self {
        Self {
            state: State::Uncancellable(handle),
        }
    }

    pub(crate) fn job(rx: oneshot::Receiver<Result<T>>) -> Self {
        Self {
            state: State::Job(rx),
        }
    }

    /// A task that is already complete.
    pub fn ready(result: Result<T>) -> Self {
        Self {
            state: State::Ready(Some(result)),
        }
    }

    /// Let the work run to completion without awaiting it.
    pub fn detach(mut self) {
        self.state = State::Detached;
    }
}

pub(crate) fn join_error(e: tokio::task::JoinError) -> Error {
    if e.is_cancelled() {
        Error::Cancelled
    } else {
        Error::other(format!("background task failed: {e}"))
    }
}

// No field is structurally pinned (`Ready` holds the value by `Option`), so moving is fine.
impl<T> Unpin for CoreTask<T> {}

impl<T> Future for CoreTask<T> {
    type Output = Result<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<T>> {
        let this = self.get_mut();
        match &mut this.state {
            State::Spawned(handle) | State::Uncancellable(handle) => Pin::new(handle)
                .poll(cx)
                .map(|r| r.unwrap_or_else(|e| Err(join_error(e)))),
            State::Job(rx) => Pin::new(rx)
                .poll(cx)
                .map(|r| r.unwrap_or(Err(Error::Cancelled))),
            State::Ready(result) => Poll::Ready(
                result
                    .take()
                    .unwrap_or_else(|| Err(Error::other("CoreTask polled after completion"))),
            ),
            State::Detached => Poll::Ready(Err(Error::other("CoreTask was detached"))),
        }
    }
}

impl<T> Drop for CoreTask<T> {
    fn drop(&mut self) {
        if let State::Spawned(handle) = &self.state {
            handle.abort();
        }
    }
}
