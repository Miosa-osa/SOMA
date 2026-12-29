//! The API version of the request a thread is answering, for the failures worded by version.

use std::{cell::Cell, marker::PhantomData};

use crate::{
    envelope::ApiError,
    http::request::Request,
    version::{API_VERSION_HEADER, ApiVersion},
};

/// The first API version whose callers are sent the refusal codes that version added for
/// conditions an earlier one already answered: `operation_in_progress` (ADR 0091), the capture
/// refusals `sandbox_paused`, `memory_plugged` and `volume_not_attached` (ADR 0093),
/// `turn_busy` from a stop, a suspension or a destroy (ADR 0115) and from any operation whose
/// machine could not take the request (ADR 0108), and `VolumeBusy` from a restore or a
/// fork (ADR 0053) and from a destroy that has a restore left to undo (ADR 0063).
///
/// A caller that states an earlier version, or none, was written against a service that
/// answered each of those conditions with another code, and is still answered that way: a code
/// it has never seen is not an addition to a caller that matches on the old one.
pub const IN_PROGRESS_SINCE: ApiVersion = ApiVersion::new(1, 18);

/// The first API version whose callers are sent what a guest did around its checkpoint
/// (ADR 0121). Every other one is sent the receipt it knows, member for member.
const CHECKPOINT_GUEST_SINCE: ApiVersion = ApiVersion::new(1, 19);

thread_local! {
    /// The version the request this thread is answering states.
    /// None outside a request: nothing there stated a version, so nothing there is sent a
    /// code that only a stated version asks for.
    static STATED: Cell<Option<ApiVersion>> = const { Cell::new(None) };
}

/// The request a thread is answering, for as long as this is held.
///
/// [`crate::handle`] holds one for the whole of a request, which it serves on one thread, so
/// every failure translated on the way is worded for the API version that request stated. It
/// is not `Send`: it ends on the thread it began on.
#[must_use = "the request is being answered only while this is held"]
pub struct Answering {
    outer: Option<ApiVersion>,
    thread: PhantomData<*const ()>,
}

impl Answering {
    /// Begins answering `request` on this thread.
    pub fn request(request: &Request) -> Self {
        let stated = request
            .header(API_VERSION_HEADER)
            .and_then(|stated| ApiVersion::parse(stated.trim()));
        Self {
            outer: STATED.replace(stated),
            thread: PhantomData,
        }
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        STATED.set(self.outer);
    }
}

/// Whether the request being answered on this thread stated a version that knows the codes
/// [`IN_PROGRESS_SINCE`] lists.
pub(super) fn since_in_progress() -> bool {
    states(IN_PROGRESS_SINCE)
}

/// Whether the request being answered on this thread is sent [`CHECKPOINT_GUEST_SINCE`]'s note.
pub(crate) fn since_checkpoint_guest() -> bool {
    states(CHECKPOINT_GUEST_SINCE)
}

fn states(version: ApiVersion) -> bool {
    STATED.get().is_some_and(|stated| stated >= version)
}

/// The refusal of an operation the sandbox's machine could not take now, to a caller that knows
/// it. Every other one is answered as for a host that did not answer.
///
/// The machine host served other requests for the whole wait, or could not be reached for a
/// reason of this process's own, or hung up before it listened. The message says only what holds
/// for all of them: nothing was done, so sending the request again cannot do anything twice.
pub(super) fn machine_busy() -> ApiError {
    if !since_in_progress() {
        return super::backend_error(soma::BackendFailureKind::Unavailable);
    }
    ApiError::new(
        429,
        "turn_busy",
        "the sandbox's machine could not take the request now; nothing was done, retry",
        true,
    )
}

/// The refusal of a restore, a fork or a destroy that the host's volume store was too busy for,
/// to a caller that knows it. Every other one is answered as for a store that could not be used.
///
/// The store usually lets go, so asking again is worth it a bounded number of times. The code is
/// the one the volume routes answer for the condition (ADR 0053).
pub(super) fn volume_busy() -> ApiError {
    ApiError::new(
        409,
        "VolumeBusy",
        "the host's volume store is busy with this volume or another one",
        true,
    )
}
