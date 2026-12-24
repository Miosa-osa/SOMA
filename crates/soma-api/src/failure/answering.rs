//! The API version of the request a thread is answering, for the failures worded by version.

use std::{cell::Cell, marker::PhantomData};

use crate::{
    http::request::Request,
    version::{API_VERSION_HEADER, ApiVersion},
};

/// The first API version whose callers are sent `operation_in_progress` (ADR 0091).
///
/// A caller that states an earlier version, or none, was written against a service that
/// answered the same condition `409 state_conflict` with `retryable` false, and is still
/// answered that way: a code it has never seen is not an addition to a caller that matches on
/// the old one.
pub const IN_PROGRESS_SINCE: ApiVersion = ApiVersion::new(1, 16);

thread_local! {
    /// Whether the request this thread is answering states [`IN_PROGRESS_SINCE`] or later.
    /// False outside a request: nothing there stated a version, so nothing there is sent a
    /// code that only a stated version asks for.
    static SINCE_IN_PROGRESS: Cell<bool> = const { Cell::new(false) };
}

/// The request a thread is answering, for as long as this is held.
///
/// [`crate::handle`] holds one for the whole of a request, which it serves on one thread, so
/// every failure translated on the way is worded for the API version that request stated. It
/// is not `Send`: it ends on the thread it began on.
#[must_use = "the request is being answered only while this is held"]
pub struct Answering {
    outer: bool,
    thread: PhantomData<*const ()>,
}

impl Answering {
    /// Begins answering `request` on this thread.
    pub fn request(request: &Request) -> Self {
        let since = request
            .header(API_VERSION_HEADER)
            .and_then(|stated| ApiVersion::parse(stated.trim()))
            .is_some_and(|stated| stated >= IN_PROGRESS_SINCE);
        Self {
            outer: SINCE_IN_PROGRESS.replace(since),
            thread: PhantomData,
        }
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        SINCE_IN_PROGRESS.set(self.outer);
    }
}

/// Whether the request being answered on this thread stated a version that knows
/// `operation_in_progress`.
pub(super) fn since_in_progress() -> bool {
    SINCE_IN_PROGRESS.get()
}
