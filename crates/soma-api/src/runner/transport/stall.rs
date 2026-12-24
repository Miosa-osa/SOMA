//! Ending an answer whose client has stopped taking it, over HTTP/1.1 and HTTP/2.
//!
//! `hyper` takes a piece of the body, waits for room to send it and asks for nothing meanwhile, so
//! a body cannot end an answer nobody takes: it is not looked at again. What does the waiting is a
//! future this process drives, one for each HTTP/2 stream and one for an HTTP/1.1 connection.
//! [`unless_stalled`] drops that future once the client has taken nothing for
//! [`ANSWER_STALL_TIMEOUT`], and with it the body and every piece taken from it: `h2` then resets
//! the stream and forgets what it had queued on it, and an HTTP/1.1 connection closes.

use std::sync::{Arc, Mutex, PoisonError};

use tokio::time::Instant;

use crate::runner::limits::ANSWER_STALL_TIMEOUT;

tokio::task_local! {
    /// The clock of whatever sends the answer being made.
    static CLOCK: Arc<Clock>;
}

/// Since when the client has had a piece of an answer to take; `None` while it has not.
#[derive(Debug, Default)]
pub(super) struct Clock(Mutex<Option<Instant>>);

impl Clock {
    /// The clock of the stream or connection this is called on.
    pub(super) fn current() -> Arc<Self> {
        CLOCK.try_with(Arc::clone).unwrap_or_default()
    }

    /// The client has made room for one more piece, and has that one to take now.
    pub(super) fn handed_a_piece(&self) {
        self.set(Some(Instant::now()));
    }

    /// The client has everything there is.
    pub(super) fn has_none(&self) {
        self.set(None);
    }

    fn set(&self, since: Option<Instant>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = since;
    }

    fn since(&self) -> Option<Instant> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends once one piece has waited for [`ANSWER_STALL_TIMEOUT`].
    async fn stalled(&self) {
        loop {
            let since = self.since().unwrap_or_else(Instant::now);
            tokio::time::sleep_until(since + ANSWER_STALL_TIMEOUT).await;
            if self.since() == Some(since) {
                return;
            }
        }
    }
}

/// Runs what sends answers, and drops it when a client stops taking one.
pub(super) async fn unless_stalled(sending: impl Future) {
    let clock = Arc::new(Clock::default());
    tokio::select! {
        _sent = CLOCK.scope(Arc::clone(&clock), sending) => {}
        () = clock.stalled() => {}
    }
}

/// Runs each HTTP/2 stream of a connection on a task of its own, with a clock of its own.
#[derive(Clone, Copy, Debug)]
pub(super) struct Streams;

impl<F> hyper::rt::Executor<F> for Streams
where
    F: Future<Output: Send> + Send + 'static,
{
    fn execute(&self, stream: F) {
        tokio::spawn(unless_stalled(stream));
    }
}
