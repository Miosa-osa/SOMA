//! Linearizable pause handoff between a vCPU worker thread and a caller requesting a pause.
//!
//! When a checkpoint pause times out before a vCPU has committed to pausing, the caller aborts
//! the pause via [`PauseSignal::try_abort`]. Exactly one side wins the atomic transition out of
//! `REQUESTED`: either the worker claims `CLAIMED` and returns `GuestExit::Paused` promptly, or
//! the caller claims `ABORTED` and the worker absorbs any stray `EINTR` from the in-flight kick
//! without exiting or faulting.
//!
//! A hard cancellation is its own state rather than the absence of one. An interrupted `KVM_RUN`
//! that nobody asked for is retried, so a deadline has to be something the worker can read: it
//! would otherwise be indistinguishable from a signal the embedding process sent the thread.

use std::sync::atomic::{AtomicU8, Ordering};

const NONE: u8 = 0;
const REQUESTED: u8 = 1;
const CLAIMED: u8 = 2;
const ABORTED: u8 = 3;
const CANCELLED: u8 = 4;

/// Per-vCPU pause handoff state shared by [`super::VcpuRun`] and its worker thread.
pub(crate) struct PauseSignal(AtomicU8);

impl PauseSignal {
    pub(crate) const fn new() -> Self {
        Self(AtomicU8::new(NONE))
    }

    /// Requests the worker to exit `KVM_RUN` with `GuestExit::Paused`.
    pub(crate) fn request(&self) {
        self.0.store(REQUESTED, Ordering::Release);
    }

    /// Tells the worker its deadline passed, so it leaves the run loop with a timeout.
    ///
    /// Stored before the kick that follows it, and never left: a cancelled worker is joined.
    pub(crate) fn cancel(&self) {
        self.0.store(CANCELLED, Ordering::Release);
    }

    /// Aborts a pending pause request on timeout.
    ///
    /// Returns `true` when the caller won the transition (`REQUESTED -> ABORTED`), proving the
    /// worker has not committed to pausing and will stay alive. Returns `false` when the worker
    /// already claimed `CLAIMED` and is exiting with `GuestExit::Paused`.
    pub(crate) fn try_abort(&self) -> bool {
        self.0
            .compare_exchange(REQUESTED, ABORTED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Attempts to claim a pending pause request on the worker thread.
    ///
    /// Returns `true` when the worker won (`REQUESTED -> CLAIMED`) and must return
    /// `Ok(GuestExit::Paused)` with its vCPU descriptor.
    pub(crate) fn try_claim(&self) -> bool {
        self.0
            .compare_exchange(REQUESTED, CLAIMED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Returns `true` once the watchdog cancelled the run at its deadline.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire) == CANCELLED
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::PauseSignal;

    #[test]
    fn claim_and_abort_transitions_are_mutually_exclusive_and_reusable() {
        let signal = PauseSignal::new();
        assert!(!signal.try_claim());
        assert!(!signal.is_cancelled());

        signal.request();
        assert!(signal.try_claim());
        assert!(!signal.try_abort());

        // Second pause cycle that times out and aborts cleanly.
        signal.request();
        assert!(signal.try_abort());
        assert!(!signal.try_claim());
        assert!(!signal.is_cancelled(), "an aborted pause is not a deadline");

        // A later pause request succeeds after an earlier aborted pause.
        signal.request();
        assert!(signal.try_claim());

        // Hard cancellation after an aborted pause is a deadline and nothing claims it.
        signal.request();
        assert!(signal.try_abort());
        signal.cancel();
        assert!(signal.is_cancelled());
        assert!(!signal.try_claim());
    }

    #[test]
    fn concurrent_claim_and_abort_always_have_exactly_one_winner() {
        for _ in 0..1_000 {
            let signal = Arc::new(PauseSignal::new());
            signal.request();
            let barrier = Arc::new(Barrier::new(2));
            let worker_signal = Arc::clone(&signal);
            let worker_barrier = Arc::clone(&barrier);
            let worker = std::thread::spawn(move || {
                worker_barrier.wait();
                worker_signal.try_claim()
            });
            barrier.wait();
            let aborted = signal.try_abort();
            let claimed = worker.join().expect("worker");
            assert_ne!(
                aborted, claimed,
                "exactly one of claim or abort must win the handoff"
            );
            assert!(
                !signal.try_claim() && !signal.try_abort(),
                "the handoff is settled"
            );
        }
    }
}
