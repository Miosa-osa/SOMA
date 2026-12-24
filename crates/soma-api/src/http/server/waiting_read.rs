//! Serving one request on a pooled facade, and a waiting terminal read without holding one.
//!
//! Every request but one holds a facade from when it is admitted until it is answered. A terminal
//! read that asks to wait is the exception once enough of them are already waiting: see
//! [`TerminalWaits`] for why. Such a read is served as a sequence of reads that do not wait, each
//! on a facade of its own, with the service sleeping between them and holding nothing while it
//! does. The caller sees the same answer it would have had, at most one pause later. The public
//! runner serves its forwarded reads the same way, against the same bound.

use std::{thread, time::Instant};

use crate::{
    admission::{PolledRead, TerminalWaits},
    envelope::{ApiError, failure_body},
    facade::SandboxFacade,
    handler::handle,
    http::{request::Request, response::Response},
};

/// Serves `request` on a facade, or on several in turn for a waiting read beyond the bound.
pub(super) fn serve<M, F>(open_facade: &M, request: &Request, waits: &TerminalWaits) -> Response
where
    M: Fn() -> Result<F, ApiError>,
    F: SandboxFacade,
{
    let Some(polled) = PolledRead::of(request) else {
        return once(open_facade, request);
    };
    if let Some(_waiting) = waits.try_wait() {
        return once(open_facade, request);
    }
    let started = Instant::now();
    loop {
        let response = once(open_facade, polled.request());
        match polled.pause_after(&response, started) {
            Some(pause) => thread::sleep(pause),
            None => return response,
        }
    }
}

fn once<M, F>(open_facade: &M, request: &Request) -> Response
where
    M: Fn() -> Result<F, ApiError>,
    F: SandboxFacade,
{
    match open_facade() {
        Ok(mut facade) => handle(&mut facade, request),
        Err(error) => Response::new(error.status(), failure_body("request", error)),
    }
}
