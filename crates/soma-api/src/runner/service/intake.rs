//! How much of a request's body the transport may read before the runner has seen the request.
//!
//! A body is read before the request is dispatched, so everything here is decided from the
//! request line and the `Authorization` header alone. A request the runner will refuse whatever
//! its body says - an unknown route, a missing or unadmitted key - is given no body at all: it is
//! answered from its headers, and nobody can make this process hold bytes just by sending them.
//! An admitted caller's bodies are bounded one by one, and together by a budget, so that many
//! connections each within their own bound still cannot hold more than the budget at once.

use crate::runner::files::{self, FileCall};

use super::{
    MAX_BODY_BYTES, Runner,
    routing::{Route, route},
};

mod budget;

pub(super) use budget::Budget;
pub use budget::{BodyRoom, Unkept};

impl Runner {
    /// The most body bytes the transport reads for this request before handing it on; `0` is a
    /// request answered from its headers, whose body is not read at all.
    ///
    /// Every admitted request takes the loopback service's bound, except a JSON file write: that
    /// one carries a file of up to the route's own bound as base64. The key is checked before
    /// any allowance is granted, because the body is read before the request is dispatched, and
    /// a bound anyone could claim would let anyone make this process buffer it.
    #[must_use]
    pub fn body_limit(
        &self,
        method: &http::Method,
        path: &str,
        authorization: Option<&str>,
    ) -> usize {
        let route = route(method, path);
        if matches!(route, Route::Health | Route::NotFound)
            || self.keys.admit(authorization).is_err()
        {
            return 0;
        }
        match route {
            Route::Files(_, FileCall::Write) => files::MAX_JSON_WRITE_BODY_BYTES,
            _ => MAX_BODY_BYTES,
        }
    }

    /// The most bytes a body handed on as it arrives may carry, or `None` for a request whose
    /// body is read whole first.
    ///
    /// Only an upload from an admitted key is streamed, for the reason [`Self::body_limit`]
    /// gives: an unadmitted one is refused unauthorized with its body unread.
    #[must_use]
    pub fn streamed_limit(
        &self,
        method: &http::Method,
        path: &str,
        authorization: Option<&str>,
    ) -> Option<u64> {
        match route(method, path) {
            Route::Files(_, FileCall::Upload) if self.keys.admit(authorization).is_ok() => {
                Some(files::MAX_UPLOAD_BODY_BYTES)
            }
            Route::Files(_, FileCall::RawUpload) if self.keys.admit(authorization).is_ok() => {
                Some(files::MAX_UPLOAD_FILE_BYTES)
            }
            _ => None,
        }
    }

    /// Empty room in the body budget for one request, charged to the tenant its key belongs to
    /// as the body's bytes arrive ([`BodyRoom::keep`]).
    ///
    /// The caller keeps the room for as long as it holds the body.
    #[must_use]
    pub fn body_room(&self, authorization: Option<&str>) -> BodyRoom {
        let tenant = self.keys.admit(authorization).ok();
        self.bodies
            .room(tenant.map(|principal| principal.key.tenant_id.clone()))
    }
}
