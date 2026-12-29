//! An interrupt asked of a one-shot run, which ends it early and still releases what it launched.
//!
//! Only a process that calls [`watch`] is affected: every other one ends on a signal as before.

use std::sync::atomic::{AtomicBool, Ordering};

static WATCHED: AtomicBool = AtomicBool::new(false);
static RAISED: AtomicBool = AtomicBool::new(false);

/// From here on, tools this process starts are kept out of the terminal's own interrupt, so
/// Ctrl-C cannot cut a container's creation or removal in half.
pub fn watch() {
    WATCHED.store(true, Ordering::Release);
}

/// Ends the pull or the command the run waits for. Safe to call in a signal handler.
pub fn raise() {
    RAISED.store(true, Ordering::Release);
}

/// Whether the run was asked to end.
#[must_use]
pub fn raised() -> bool {
    RAISED.load(Ordering::Acquire)
}

pub(crate) fn watched() -> bool {
    WATCHED.load(Ordering::Acquire)
}
