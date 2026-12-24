//! How long the owner of a Ready session waits for each operation.
//!
//! The worker sends its guest a request of its own from time to time (ADR 0090), on the thread
//! that answers the owner, so any request can arrive behind one. A wait that ended first would
//! take a healthy machine for gone, so each of these is the time of the operation itself and
//! [`OWN_REQUEST`] on top. Whoever waits for a session from outside adds to these and never
//! states a number of its own.

use std::time::Duration;

/// How long the guest has to answer the worker's own request.
///
/// Nobody waits for the answer and the agent's limit is still about eighteen hours away, so a
/// guest that is only slow, starved of CPU or memory or behind a stalled disk, is given far more
/// than one that keeps a caller waiting.
pub const OWN_EXCHANGE: Duration = Duration::from_mins(2);

/// How long one attempt to pause the guest again after that request may take.
pub const OWN_PAUSE_GRACE: Duration = Duration::from_secs(15);

/// The longest the worker's own request keeps the owner's waiting: the exchange and one attempt
/// at the pause, with room to resume a paused guest first and to start its vCPUs again after an
/// attempt that failed.
pub const OWN_REQUEST: Duration = OWN_EXCHANGE
    .saturating_add(OWN_PAUSE_GRACE)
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
/// not a single exchange; the guest protocol bounds each record inside it. The one record that
/// takes longer adds [`crate::control::file_work`].
pub const FILE: Duration = behind_own_request(Duration::from_secs(120));
/// One terminal operation: the longest wait a read may ask for, and room for the exchange.
pub const PTY: Duration = behind_own_request(Duration::from_millis(
    soma::MAX_PTY_WAIT_MILLIS as u64 + 30_000,
));
/// Attaching or detaching the workspace.
pub const WORKSPACE: Duration = behind_own_request(Duration::from_secs(90));
/// A suspension: the acknowledgement, the pause, and reading every byte of guest memory and the
/// private head.
pub const SUSPEND: Duration = behind_own_request(Duration::from_mins(11));
/// A shutdown the guest is asked for, and the machine's evidence.
pub const STOP: Duration =
    behind_own_request(super::BOOT_DEADLINE.saturating_add(super::EXIT_GRACE));
/// An abort, until the guest can no longer run.
pub const ABORT: Duration = behind_own_request(super::EXIT_GRACE);
