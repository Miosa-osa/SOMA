//! Whether whoever asked for a filesystem operation or a command is still there to be answered.

use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

/// Tells whether the caller of one filesystem operation or one command has gone away.
///
/// An operation can wait hours behind a command of its Instance. A caller that gave up on it, and
/// went on to save the same file again, would otherwise have the old save land on the newer one.
/// So an operation that has had to wait asks this before it is sent, and is given up instead
/// with [`BackendFailureKind::MachineBusy`](crate::BackendFailureKind::MachineBusy). One that was
/// sent is never taken back. A command is held to the same, because a caller that sends it again
/// would otherwise have it run twice.
#[derive(Clone)]
pub struct FileCaller(Arc<dyn Fn() -> bool + Send + Sync>);

impl FileCaller {
    /// A caller that has gone away once `gone` says so. It is asked about ten times a second.
    #[must_use]
    pub fn new(gone: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(gone))
    }

    /// `caller`, or one that never leaves, taken for gone also once `wait` from now has passed.
    ///
    /// An operation asked by it that still waits then is given up as one of a busy machine, so that
    /// its caller can be told so instead of running out of patience itself.
    #[must_use]
    pub fn waiting_at_most(caller: Option<Self>, wait: Duration) -> Self {
        let asked = Instant::now();
        Self::new(move || asked.elapsed() >= wait || caller.as_ref().is_some_and(Self::is_gone))
    }

    #[must_use]
    pub fn is_gone(&self) -> bool {
        (self.0)()
    }
}

impl fmt::Debug for FileCaller {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FileCaller")
    }
}

impl PartialEq for FileCaller {
    /// Two are equal when they watch the same caller.
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for FileCaller {}
