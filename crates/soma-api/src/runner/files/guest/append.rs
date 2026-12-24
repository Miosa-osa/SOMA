//! Adding to an existing file, in place.
//!
//! Any other write fills a temporary sibling (see `transfer`). The other writers of a file that is
//! added to hold the file itself, so a copy renamed over it, or cutting it back after a failure,
//! would take the file from under them. It is written in place, and a failure that may have left part of it there is
//! [`Stop::PartlyAppended`], which no caller is told to retry.
//!
//! It is written from the size the file had when the append began, because the guest's write names
//! an offset. What another process adds after that is overwritten, for as far as the append reaches.
//! Two appends the runner makes would do that to each other too, so it makes one at a time for each
//! sandbox (`Sandboxes::appends`).

use soma::{BackendFailureKind, ManagedFailure, ManagedStateError};

use super::{
    GuestFiles, Stop,
    transfer::{TRANSFER, write_ranges},
};
use crate::runner::files::path::GuestPath;

/// Adds `contents` to the existing file at `path`, which was `start` bytes long.
pub(super) fn append(
    guest: &mut dyn GuestFiles,
    path: &GuestPath,
    start: u64,
    contents: &[u8],
) -> Result<u64, Stop> {
    let mut end = start;
    // A write of no bytes opens the file as every other one does and adds nothing, so a file that
    // cannot be written to is refused here, with its cause and certainly unchanged.
    write_ranges(guest, path, &mut end, &[], false)?;
    // The guest writes one transfer as many records and opens the file for each, so a refusal from
    // here on, whatever its cause, may follow records that were written.
    let mut transfers = contents.chunks(TRANSFER).enumerate();
    let written = transfers.try_for_each(|(index, transfer)| {
        if index > 0 {
            // Begun, it is finished, also for a client that went away: half a line is worse than
            // one.
            guest.to_the_end();
        }
        write_ranges(guest, path, &mut end, transfer, false)
    });
    match written {
        Ok(()) => Ok(end),
        Err(stop) if end == start && never_asked(&stop) => Err(stop),
        Err(_) => Err(Stop::PartlyAppended),
    }
}

/// Whether an operation that stopped this way is known not to have reached the guest.
pub(super) const fn never_asked(stop: &Stop) -> bool {
    match stop {
        Stop::Failed(ManagedFailure::Backend(kind)) => matches!(
            kind,
            BackendFailureKind::MachineBusy
                | BackendFailureKind::SandboxPaused
                | BackendFailureKind::ResourceConflict
                | BackendFailureKind::Unsupported
        ),
        // An operation conflict is the engine finding that the backend, which was asked, answered
        // about another operation.
        Stop::Failed(ManagedFailure::State(ManagedStateError::OperationConflict))
        | Stop::Refused(_)
        | Stop::Unexpected
        | Stop::PartlyAppended
        | Stop::NoRoom
        | Stop::Replaced => false,
        // The engine's own record refused the operation before any backend was asked.
        Stop::Failed(_) => true,
    }
}
