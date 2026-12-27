//! How long the file at a path is, also when the path is a symbolic link to it.

use soma::{FileKind, FileRefusal};

use super::{GuestFiles, Stop, stat, transfer::read_range};
use crate::runner::files::path::GuestPath;

/// The size of the file at `path`; a directory is refused.
///
/// The guest reports a link as neither file nor directory, and its size as 0. Its reads follow the
/// link, so the file's end is found there: a byte is read at twice the distance each time until
/// there is none, and then halfway between the last two, at most about 130 reads for the largest file.
pub(crate) fn file_size(guest: &mut dyn GuestFiles, path: &GuestPath) -> Result<u64, Stop> {
    let found = stat(guest, path)?;
    match found.kind {
        FileKind::File => return Ok(found.size),
        FileKind::Directory => return Err(Stop::Refused(FileRefusal::WrongKind)),
        FileKind::Other => {}
    }
    let mut holds = |offset| read_range(guest, path, offset, 1).map(|(byte, _)| !byte.is_empty());
    let mut end = 0_u64;
    let mut least = 0;
    while holds(end)? {
        least = end + 1;
        // No file is this long: the guest makes up bytes.
        end = least.checked_mul(2).ok_or(Stop::Unexpected)?;
    }
    // There is a byte before `least` and none at `end`.
    while least < end {
        let middle = least + (end - least) / 2;
        if holds(middle)? {
            least = middle + 1;
        } else {
            end = middle;
        }
    }
    Ok(end)
}
