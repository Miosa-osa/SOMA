//! Whether the host's disk refused writes of a machine that was read into a Suspension.
//!
//! The guest is not told in time and cannot say it: its kernel drops a page whose write failed,
//! and it has acknowledged the suspension by then. The process that held the machine counted the
//! refusals, and writes this beside the members when there were any.

use std::{fs, io, path::Path};

/// The note's name in the staging directory. It is no member, so it is not sealed.
const LOST_WRITES: &str = "lost-writes";

/// Writes down that `count` writes of the machine read into `staging` were refused, if any were.
pub(crate) fn note(staging: &Path, count: u32) -> io::Result<()> {
    if count == 0 {
        return Ok(());
    }
    fs::write(staging.join(LOST_WRITES), count.to_string())
}

/// Whether the process that read the machine noted a refused write. One of an earlier build
/// notes none.
pub(super) fn noted(staging: &Path) -> io::Result<bool> {
    staging.join(LOST_WRITES).try_exists()
}
