//! A waiting terminal read served as reads that do not wait, for both listening surfaces.
//!
//! [`TerminalWaits`](super::TerminalWaits) says how many reads may wait inside a guest. A read
//! past that bound is served as a sequence of reads that ask for no wait, each on a facade of its
//! own, with the surface sleeping between them and holding nothing while it does. This module is
//! the part of that both surfaces share: which request is such a read, the request each poll
//! sends, and whether an answer ends the wait. The loop itself stays with each surface, because
//! the loopback service sleeps a thread and the public runner sleeps a task.

use std::time::{Duration, Instant};

use crate::{
    http::{request::Request, response::Response},
    route::{Route, TerminalOperation, resolve},
};

/// How long a surface sleeps between two reads it makes on a caller's behalf.
///
/// It is the longest such a caller waits for output that is already there, and it bounds how
/// often one overflowing terminal addresses its guest.
const PAUSE: Duration = Duration::from_millis(100);

/// One terminal read that asked to wait, as the reads that serve it outside the guest.
#[derive(Debug)]
pub struct PolledRead {
    wait: Duration,
    unwaiting: Request,
}

impl PolledRead {
    /// The polled form of `request`, when it is a terminal read that asks to wait.
    ///
    /// `None` is every other request, and a read whose wait the handler will refuse: those are
    /// served once, exactly as they were sent.
    #[must_use]
    pub fn of(request: &Request) -> Option<Self> {
        let Ok(Route::Terminal(_, TerminalOperation::Read)) = resolve(request) else {
            return None;
        };
        let mut body: serde_json::Value = serde_json::from_slice(&request.body).ok()?;
        let wait = body.get("wait_ms")?.as_u64()?;
        if wait == 0 || wait > u64::from(soma::MAX_PTY_WAIT_MILLIS) {
            return None;
        }
        body.as_object_mut()?
            .insert("wait_ms".to_owned(), serde_json::Value::from(0));
        let mut unwaiting = request.clone();
        unwaiting.body = serde_json::to_vec(&body).ok()?;
        Some(Self {
            wait: Duration::from_millis(wait),
            unwaiting,
        })
    }

    /// The same read asking for no wait, which every poll sends.
    #[must_use]
    pub const fn request(&self) -> &Request {
        &self.unwaiting
    }

    /// How long to sleep before reading again, or `None` when `response` is the answer.
    ///
    /// `started` is when the first poll was sent. Output, the end of the session, a refusal by
    /// the guest and every failure end the wait, because the caller must be told those now
    /// rather than after a wait that cannot change them. So does the caller's wait running out.
    #[must_use]
    pub fn pause_after(&self, response: &Response, started: Instant) -> Option<Duration> {
        let left = self.wait.checked_sub(started.elapsed())?;
        (!left.is_zero() && read_nothing(response)).then(|| left.min(PAUSE))
    }
}

/// Whether a read was answered with no output from a session that is still open.
fn read_nothing(response: &Response) -> bool {
    if response.status != 200 {
        return false;
    }
    let Ok(envelope) = serde_json::from_slice::<serde_json::Value>(&response.body) else {
        return false;
    };
    let result = &envelope["result"];
    result.get("refusal").is_none()
        && result["ended"] == false
        && result["output"]["byte_length"] == 0
}
