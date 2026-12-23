//! Work a request starts and the runner finishes, whether or not the request is still there.
//!
//! A command or a destroy takes its sandbox's lifecycle slot before it calls the engine. The
//! transport drops a request's future the moment its client goes away, and a future dropped
//! between taking the slot and giving it back would leave the sandbox busy for ever: no later
//! command or destroy could start, and the reaper passes over a busy sandbox. The engine call
//! itself is not cancelled by the drop, so the slot may not simply be given back early either.
//! The work therefore runs in a task of its own and always reaches its end, and the request only
//! waits for it.

//!
//! The result changes hands under one lock, so it is taken exactly once: by the request, which
//! then answers with it, or by `orphaned` when the request went away, whichever side notices.
//! A channel alone would not do. A send succeeds while the receiver merely exists, so a request
//! dropped after the send and before its next poll would leave the result read by nobody, and
//! the journal line it carries - a billing record - would be lost.

use std::{
    future::Future,
    sync::{Arc, Mutex, PoisonError},
};

/// What the task and the request share: the result on its way from one to the other.
struct Handoff<T, F> {
    /// The finished work's result, until the request takes it.
    result: Option<T>,
    /// What gets the result when the request cannot; taken by whoever calls it.
    orphaned: Option<F>,
    /// The request is gone and will take nothing.
    abandoned: bool,
}

/// The request's end of the hand-off. Dropping it without the result having been taken is how
/// the runner learns the request went away.
struct Waiting<T, F: FnOnce(T)>(Arc<Mutex<Handoff<T, F>>>);

impl<T, F: FnOnce(T)> Drop for Waiting<T, F> {
    fn drop(&mut self) {
        let unread = {
            let mut handoff = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            handoff.abandoned = true;
            // `orphaned` is left where it is while there is no result: the task will need it.
            match handoff.result.take() {
                Some(result) => handoff.orphaned.take().map(|orphaned| (result, orphaned)),
                None => None,
            }
        };
        if let Some((result, orphaned)) = unread {
            orphaned(result);
        }
    }
}

/// Runs `work` to its end and hands its result to the request that asked for it.
///
/// When that request is gone by the time the work ends, or goes before it has taken the result,
/// `orphaned` gets the result instead, so the paperwork the answer would have carried is still
/// written. `None` means the work itself was lost, which only a panic inside it causes.
pub(super) async fn finish<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
    orphaned: impl FnOnce(T) + Send + 'static,
) -> Option<T> {
    let handoff = Arc::new(Mutex::new(Handoff {
        result: None,
        orphaned: Some(orphaned),
        abandoned: false,
    }));
    let waiting = Waiting(Arc::clone(&handoff));
    let (ended, end) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let result = work.await;
        let unread = {
            let mut handoff = handoff.lock().unwrap_or_else(PoisonError::into_inner);
            if handoff.abandoned {
                handoff.orphaned.take().map(|orphaned| (result, orphaned))
            } else {
                handoff.result = Some(result);
                None
            }
        };
        if let Some((result, orphaned)) = unread {
            orphaned(result);
        }
        // Only a wake: the result is already where the request, or its drop, will find it.
        let _woken = ended.send(());
    });
    end.await.ok()?;
    waiting
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .result
        .take()
}
