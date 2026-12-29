//! How long the owner of a Ready session waits for each operation.
//!
//! The worker sends its guest a request of its own from time to time (ADR 0090), on the thread
//! that answers the owner, so any request can arrive behind one. A wait that ended first would
//! take a healthy machine for gone, so each of these is the time of the operation itself and
//! [`OWN_REQUEST`] on top. Whoever waits for a session from outside adds to these and never
//! states a number of its own.

use std::time::Duration;

use soma_guest::FLUSH_BUDGET;

/// How long the guest has to answer the worker's own request.
///
/// Nobody waits for the answer and the agent's limit is still about eighteen hours away, so a
/// guest that is only slow, starved of CPU or memory or behind a stalled disk, is given far more
/// than one that keeps a caller waiting.
pub const OWN_EXCHANGE: Duration = Duration::from_mins(2);

/// How long one attempt to pause the guest may take, for its owner, for a workspace change or after
/// that request. A vCPU, or a disk request of the host, that takes longer costs the attempt and not
/// the machine, which runs on.
pub const PAUSE_GRACE: Duration = Duration::from_secs(15);

/// The same where the machine cannot serve on without the pause.
pub const LAST_PAUSE_GRACE: Duration = Duration::from_secs(60);

/// How long reading a suspended machine may take before it is abandoned.
pub const SUSPEND_CAPTURE: Duration = Duration::from_mins(10);

/// The longest the worker's own request keeps the owner's waiting: the exchange and one attempt
/// at the pause, with room to resume a paused guest first and to start its vCPUs again after an
/// attempt that failed.
pub const OWN_REQUEST: Duration = OWN_EXCHANGE
    .saturating_add(PAUSE_GRACE)
    .saturating_add(Duration::from_secs(15));

/// The wait for an operation that itself takes at most `work`.
#[must_use]
pub const fn behind_own_request(work: Duration) -> Duration {
    OWN_REQUEST.saturating_add(work)
}

/// One memory request or read: a flag write and a counter read.
pub const MEMORY: Duration = behind_own_request(Duration::from_secs(5));
/// A pause or a resume.
pub const PAUSE: Duration = behind_own_request(super::BOOT_DEADLINE);
/// One whole filesystem operation.
///
/// A whole-file transfer is several bounded records rather than one, so this covers the loop and
/// not a single exchange; the guest protocol bounds each record inside it, and all the records of
/// a read together with [`soma_guest::FILE_READ_BUDGET`]. The one record that takes longer adds [`crate::control::file_work`].
pub const FILE: Duration = behind_own_request(Duration::from_secs(120));
/// One terminal operation: the longest wait a read may ask for, and room for the exchange.
pub const PTY: Duration = behind_own_request(Duration::from_millis(
    soma::MAX_PTY_WAIT_MILLIS as u64 + 30_000,
));
/// Attaching or detaching the workspace: the guest's unmount or mount, the pause in which its disk
/// changes, and undoing whichever of the two came first.
pub const WORKSPACE: Duration = behind_own_request(
    FLUSH_BUDGET
        .saturating_mul(2)
        .saturating_add(PAUSE_GRACE)
        .saturating_add(LAST_PAUSE_GRACE)
        .saturating_add(Duration::from_secs(30)),
);
/// A suspension: the acknowledgement, the pause, and reading every byte of guest memory and the
/// private head.
pub const SUSPEND: Duration = behind_own_request(
    FLUSH_BUDGET
        .saturating_add(LAST_PAUSE_GRACE)
        .saturating_add(SUSPEND_CAPTURE)
        .saturating_add(Duration::from_mins(1)),
);
/// How long a capture waits to learn what its guest can do, and how long for each answer after
/// that beyond the time the guest was given for its work. A guest that is slower is captured as
/// it is and keeps its machine; its answers are read once the capture is over.
pub const CAPTURE_PATIENCE: Duration = Duration::from_secs(10);
/// A checkpoint whose capture takes at most `work`, from a guest that may take `flush_millis` to
/// write its files: the patience above for the level, the hold and the release, each spent at most
/// twice, on the wait for an answer and on the answer itself, and the hold's once more when it was
/// late.
#[must_use]
pub const fn checkpoint(work: Duration, flush_millis: Option<u32>) -> Duration {
    let flush = match flush_millis {
        Some(millis) => Duration::from_millis(millis as u64),
        None => Duration::ZERO,
    };
    behind_own_request(
        work.saturating_add(flush)
            .saturating_add(CAPTURE_PATIENCE.saturating_mul(8)),
    )
}
/// A shutdown the guest is asked for, and the machine's evidence.
pub const STOP: Duration = stop(FLUSH_BUDGET);

/// The same for a guest that is given `flush` to write what it holds.
#[must_use]
pub const fn stop(flush: Duration) -> Duration {
    behind_own_request(
        flush
            .saturating_add(super::BOOT_DEADLINE)
            .saturating_add(super::EXIT_GRACE),
    )
}
/// An abort, until the guest can no longer run.
pub const ABORT: Duration = behind_own_request(super::EXIT_GRACE);
