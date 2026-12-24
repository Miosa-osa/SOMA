//! One forwarded request on a pooled facade, and a waiting terminal read without holding one.
//!
//! The runner leases from the pool the loopback listener leases from, so a forwarded terminal
//! read that waits inside its guest holds one of the same facades for the whole wait. It is
//! therefore counted against the same [`TerminalWaits`](crate::admission::TerminalWaits), and a
//! read past that bound is served the way the loopback listener serves one: as reads that do not
//! wait, each on a lease of its own, with this task sleeping between them and holding nothing.

use std::time::Instant;

use crate::{
    admission::PolledRead,
    handler::handle,
    http::{request::Request, response::Response},
    runner::backend::{Busy, CallTiming},
};

use super::Runner;

#[cfg(test)]
#[path = "waiting_read_tests.rs"]
mod tests;

impl Runner {
    /// Answers `request` from the loopback handler, on one lease or on several in turn.
    ///
    /// The timing of a polled read is the sum of its polls, so the sleeps between them are in
    /// neither segment: no facade was waited for or held during them.
    pub(super) async fn served(&self, request: Request) -> Result<(Response, CallTiming), Busy> {
        let Some(polled) = PolledRead::of(&request) else {
            return self
                .backend
                .call(move |facade| handle(facade, &request))
                .await;
        };
        if let Some(waiting) = self.backend.terminal_waits().try_wait() {
            // The place is given back when the call ends, not when this request does: a caller
            // that goes away leaves its read waiting in the guest with the facade still held.
            return self
                .backend
                .call(move |facade| {
                    let _waiting = waiting;
                    handle(facade, &request)
                })
                .await;
        }
        let started = Instant::now();
        let mut spent = CallTiming::default();
        loop {
            let poll = polled.request().clone();
            let (response, call) = self
                .backend
                .call(move |facade| handle(facade, &poll))
                .await?;
            spent.pool += call.pool;
            spent.exec += call.exec;
            match polled.pause_after(&response, started) {
                Some(pause) => tokio::time::sleep(pause).await,
                None => return Ok((response, spent)),
            }
        }
    }
}
