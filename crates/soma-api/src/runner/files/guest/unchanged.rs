//! Whether a file that was read piece by piece was one file all along.
//!
//! The guest opens the path again for every record it reads, so a file longer than one record that
//! is replaced meanwhile gives its old beginning and the new file's rest. The guest names no
//! identity to tell the two apart by, so a read of several records ends by reading the first of
//! them again: a file that was replaced, or rewritten from its start, is refused, and one that only
//! grew is not. A replacement that has the same bytes there is not noticed, and neither is a change
//! in place behind them.

use super::{GuestFiles, Stop, transfer::read_range};
use crate::runner::files::path::GuestPath;

/// The most the guest reads from one open of a file.
pub(super) const RECORD: usize = soma_guest::MAX_CHUNK_BYTES;

/// The part of what was read that the first open of the file returned.
pub(crate) fn beginning(contents: &[u8]) -> &[u8] {
    &contents[..contents.len().min(RECORD)]
}

/// Checks, once the rest has been read, that what is at `path` still has the bytes it had where
/// the read began, at `offset`.
///
/// # Errors
///
/// Returns [`Stop::Replaced`] when it does not, and why the guest did not say otherwise.
pub(crate) fn still_begins_with(
    guest: &mut dyn GuestFiles,
    path: &GuestPath,
    offset: u64,
    beginning: &[u8],
) -> Result<(), Stop> {
    let (now, _end) = read_range(guest, path, offset, beginning.len())?;
    if now == beginning {
        Ok(())
    } else {
        Err(Stop::Replaced)
    }
}
