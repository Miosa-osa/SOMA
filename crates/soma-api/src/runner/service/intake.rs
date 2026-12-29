//! How much of a request's body the transport may read before the runner has seen the request.
//!
//! A body is read before the request is dispatched, so everything here is decided from the
//! request line and the `Authorization` header alone. A request the runner will refuse whatever
//! its body says - an unknown route, a missing or unadmitted key - is given no body at all: it is
//! answered from its headers, and nobody can make this process hold bytes just by sending them.
//! An admitted caller's bodies are bounded one by one, and together by a budget, so that many
//! connections each within their own bound still cannot hold more than the budget at once. An upload
//! is charged to a second budget of the same size, for as much of it as has not reached the guest.
//!
//! What is decided is one value, from one look at the key. A request whose body is not read is
//! answered here and goes no further, so a key that arrives a moment later cannot turn an unread
//! body into an empty one: an upload would have published an empty file for it.

use crate::runner::{
    files::{self, FileCall},
    keys::Refusal,
};

use super::{
    MAX_BODY_BYTES, Runner, RunnerResponse,
    routing::{Route, route},
    timing::Timing,
};

mod budget;

pub(super) use budget::Budget;
pub use budget::{BodyRoom, Unkept};

/// What the transport does with one request's body.
#[derive(Debug)]
pub enum Intake {
    /// Leaves it unread and sends this answer; the runner is not asked again.
    Answered(Box<RunnerResponse>),
    /// Hands it on as it arrives, up to `limit` bytes, the pieces that wait charged beside `room`.
    Streamed { limit: u64, room: BodyRoom },
    /// Reads it whole first, up to `limit` bytes, charging `room` as they arrive
    /// ([`BodyRoom::keep`]). The transport keeps the room for as long as it holds the body.
    Whole { limit: usize, room: BodyRoom },
}

impl Runner {
    /// Decides what the transport does with this request's body, before any of it is read.
    ///
    /// Every admitted request takes the loopback service's bound, except a JSON file write: that
    /// one carries a file of up to the route's own bound as base64. An upload is streamed. The
    /// key is checked before any allowance is granted, because a bound anyone could claim would
    /// let anyone make this process buffer it.
    #[must_use]
    pub fn intake(&self, method: &http::Method, path: &str, authorization: Option<&str>) -> Intake {
        let route = route(method, path);
        let answered = |response: RunnerResponse| {
            Intake::Answered(Box::new(
                response.header("server-timing", Timing::default().header()),
            ))
        };
        match route {
            Route::Health => return answered(self.health()),
            Route::NotFound => return answered(RunnerResponse::refusal(404, "not_found")),
            _ => {}
        }
        let principal = match self.keys.admit(authorization) {
            Ok(principal) => principal,
            Err(refusal) => return answered(unadmitted(refusal)),
        };
        let streamed = |limit| Intake::Streamed {
            limit,
            room: self.uploads.room(Some(principal.key.tenant_id.clone())),
        };
        let limit = match route {
            Route::Files(_, FileCall::Upload) => return streamed(files::MAX_UPLOAD_BODY_BYTES),
            Route::Files(_, FileCall::RawUpload) => return streamed(files::MAX_UPLOAD_FILE_BYTES),
            Route::Files(_, FileCall::Write) => files::MAX_JSON_WRITE_BODY_BYTES,
            _ => MAX_BODY_BYTES,
        };
        Intake::Whole {
            limit,
            room: self.bodies.room(Some(principal.key.tenant_id.clone())),
        }
    }
}

/// The answer to a request whose key the table does not admit.
pub(super) fn unadmitted(refusal: Refusal) -> RunnerResponse {
    match refusal {
        Refusal::Unauthorized => RunnerResponse::refusal(401, "unauthorized"),
        Refusal::Forbidden => RunnerResponse::refusal(403, "forbidden"),
        Refusal::NotLoaded => RunnerResponse::feed_stale(),
    }
}
