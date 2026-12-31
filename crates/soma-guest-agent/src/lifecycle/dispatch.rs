//! Single-request dispatch helpers for the guest-agent lifecycle loop.

use std::time::Instant;

use soma_guest::{
    ControlFailureClass, ControlIo, ExtraVolumeRequest, FileRequest, GuestControl, GuestRequest,
    HoldRequest, MAX_BULK_CHUNK_BYTES, MAX_CHUNK_BYTES, PtyRequest, WorkspaceAction,
};

use crate::filesystem;
use crate::hold;
use crate::hotplug;
use crate::pty::Terminal;
use crate::repair::Fault;

use super::{OUTCOME_BUDGET, TERMINAL_BUDGET};

/// Checks for `virtio-mem` hotplug changes right after a request arrives and before it runs.
///
/// The first request after `Prepare` or reconnect, and every `Execute`, bypass the 250 ms rate
/// limit so primed claims and live resizes rescale `/tmp` and dirty-writeback caps before any
/// command or file write touches `/tmp`.
pub(super) fn rescale_before(request: &GuestRequest, first_request: &mut bool) {
    if *first_request || matches!(request, GuestRequest::Execute { .. }) {
        *first_request = false;
        hotplug::rescale_now();
    } else if !matches!(
        request,
        GuestRequest::Shutdown { .. } | GuestRequest::Suspend { .. }
    ) {
        hotplug::rescale_if_memory_changed();
    }
}

pub(super) fn hold<I: ControlIo>(
    control: GuestControl<I>,
    request: HoldRequest,
    reconnect: impl FnOnce() -> Result<GuestControl<I>, Fault>,
) -> Result<GuestControl<I>, Fault> {
    let outcome = hold::perform(request);
    match control.hold_outcome(outcome, Instant::now() + OUTCOME_BUDGET) {
        // This may be a copy captured meanwhile, whose session ended with the capture.
        Err(error) if error.class() == ControlFailureClass::Io => reconnect(),
        answered => answered.map_err(|_| Fault::Control),
    }
}

pub(super) fn file<I: ControlIo>(
    control: GuestControl<I>,
    request: &FileRequest,
) -> Result<GuestControl<I>, Fault> {
    let max_chunk = if control.is_bulk_cipher() {
        MAX_BULK_CHUNK_BYTES
    } else {
        MAX_CHUNK_BYTES
    };
    let outcome = filesystem::perform_with_limit(request, max_chunk);
    control
        .file_outcome(&outcome, Instant::now() + OUTCOME_BUDGET)
        .map_err(|_| Fault::Control)
}

pub(super) fn workspace<I: ControlIo>(
    control: GuestControl<I>,
    storage: &mut crate::boot::Storage,
    action: WorkspaceAction,
) -> Result<GuestControl<I>, Fault> {
    let outcome = storage.perform_workspace(action);
    control
        .workspace_outcome(outcome, Instant::now() + OUTCOME_BUDGET)
        .map_err(|_| Fault::Control)
}

pub(super) fn extra_volume<I: ControlIo>(
    control: GuestControl<I>,
    storage: &mut crate::boot::Storage,
    request: ExtraVolumeRequest,
) -> Result<GuestControl<I>, Fault> {
    let outcome = storage.perform_extra_volume(request);
    control
        .extra_volume_outcome(outcome, Instant::now() + OUTCOME_BUDGET)
        .map_err(|_| Fault::Control)
}

pub(super) fn pty<I: ControlIo>(
    control: GuestControl<I>,
    terminal: &mut Terminal,
    request: &PtyRequest,
) -> Result<GuestControl<I>, Fault> {
    let outcome = terminal.perform(request);
    control
        .pty_outcome(&outcome, Instant::now() + TERMINAL_BUDGET)
        .map_err(|_| Fault::Control)
}
