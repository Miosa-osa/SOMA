//! The siblings of writes that never ended, because this service was killed while it filled them.

use soma::FileKind;

use super::{GuestFiles, Stop, list, remove, stat, transfer::is_temporary_name};
use crate::runner::files::path::GuestPath;

/// For how many seconds nothing was written to a sibling whose write is over. One that is still
/// being filled gets a transfer far more often, also from another process.
const ABANDONED_AFTER: u64 = 60 * 60;

/// The most siblings one write removes; the next one goes on.
const MOST: usize = 16;

/// Removes the abandoned siblings in the directory of `fresh`, a file that was made just now.
///
/// `fresh` gives the time, because the clock of a guest need not agree with the host's. A listing
/// too long for one answer is looked at only as far as that goes.
pub(super) fn remove_beside(guest: &mut dyn GuestFiles, fresh: &GuestPath) -> Result<(), Stop> {
    let (entries, _more) = list(guest, &fresh.parent())?;
    let mut others = entries
        .into_iter()
        .filter(|entry| entry.kind == FileKind::File)
        .filter_map(|entry| {
            let modified = entry.metadata?.modified;
            let name = String::from_utf8(entry.name).ok()?;
            (is_temporary_name(&name) && name != fresh.file_name()).then_some((name, modified))
        })
        .peekable();
    if others.peek().is_none() {
        return Ok(());
    }
    let now = stat(guest, fresh)?.modified;
    others
        .filter(|(_, modified)| now.saturating_sub(*modified) >= ABANDONED_AFTER)
        .take(MOST)
        .try_for_each(|(name, _)| remove(guest, &fresh.sibling(&name), false))
}
