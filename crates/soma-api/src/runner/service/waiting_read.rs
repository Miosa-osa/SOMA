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
    facade::SandboxFacade,
    handler::handle,
    http::{request::Request, response::Response},
    runner::backend::{Backend, Busy, CallTiming},
};

use super::{
    Runner,
    transitions::{Note, watched},
};

#[cfg(test)]
#[path = "waiting_read_tests.rs"]
mod tests;

impl Runner {
    /// Answers `request` from the loopback handler, on one lease of `backend` or on several in
    /// turn.
    ///
    /// The timing of a polled read is the sum of its polls, so the sleeps between them are in
    /// neither segment: no facade was waited for or held during them. `note` is what a request
    /// that resizes the sandbox leaves in the journal.
    pub(super) async fn served(
        &self,
        backend: &Backend,
        request: Request,
        note: Option<Note>,
    ) -> Result<(Response, CallTiming), Busy> {
        let Some(polled) = PolledRead::of(&request) else {
            // A resize that did not answer may still have happened, and its line says what is true.
            let resized = |_: &mut dyn SandboxFacade, answer: &Response| {
                answer.status == 200 || answer.status >= 500
            };
            return backend
                .call(move |facade| {
                    watched(note, facade, |facade| handle(facade, &request), resized)
                })
                .await;
        };
        if let Some(waiting) = backend.terminal_waits().try_wait() {
            // The place is given back when the call ends, not when this request does: a caller
            // that goes away leaves its read waiting in the guest with the facade still held.
            return backend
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
            let (response, call) = backend.call(move |facade| handle(facade, &poll)).await?;
            spent.pool += call.pool;
            spent.exec += call.exec;
            match polled.pause_after(&response, started) {
                Some(pause) => tokio::time::sleep(pause).await,
                None => return Ok((response, spent)),
            }
        }
    }
}
