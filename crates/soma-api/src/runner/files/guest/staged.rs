//! A file being written beside its target, published by one rename once it is whole.
//!
//! A JSON write fills its sibling in one call; an upload fills it as the body arrives, one
//! transfer at a time, with the network between them. Both publish the same way: the sibling is
//! given its mode and renamed over the target, so a reader sees the old file or the new one, and
//! a write that stops part way leaves the target as it was once its sibling is discarded.

use super::{
    GuestFiles, Stop, make_directory, remove, rename, set_mode,
    transfer::{temporary_name, write_ranges},
};
use crate::runner::files::path::GuestPath;

/// One sibling being filled.
#[derive(Clone, Debug)]
pub(crate) struct Staged {
    temporary: GuestPath,
    target: GuestPath,
    /// How much of the sibling is filled; the write at zero is the one that creates it.
    written: u64,
}

impl Staged {
    /// Makes the target's directory and names the sibling the bytes will fill.
    pub(crate) fn begin(guest: &mut dyn GuestFiles, target: GuestPath) -> Result<Self, Stop> {
        make_directory(guest, &target.parent())?;
        Ok(Self {
            temporary: target.sibling(&temporary_name()),
            target,
            written: 0,
        })
    }

    /// Adds `bytes` to the end of the sibling.
    pub(crate) fn append(&mut self, guest: &mut dyn GuestFiles, bytes: &[u8]) -> Result<(), Stop> {
        if bytes.is_empty() {
            return Ok(());
        }
        let create = self.written == 0;
        write_ranges(guest, &self.temporary, &mut self.written, bytes, create)
    }

    /// Makes the sibling ready to publish: it exists, also when no byte was written, with `mode`.
    pub(crate) fn settle(&mut self, guest: &mut dyn GuestFiles, mode: u32) -> Result<(), Stop> {
        if self.written == 0 {
            // An empty file is still a file: the sibling is created with no bytes in it.
            write_ranges(guest, &self.temporary, &mut self.written, &[], true)?;
        }
        set_mode(guest, &self.temporary, mode)
    }

    /// Renames the sibling over the target, the one step that changes it; returns the file's size.
    pub(crate) fn publish(&self, guest: &mut dyn GuestFiles) -> Result<u64, Stop> {
        rename(guest, &self.temporary, &self.target)?;
        Ok(self.written)
    }

    /// Removes the sibling, as best it can: its removal failing changes nothing about why the
    /// write it belonged to did.
    ///
    /// It is asked for whether or not a write is known to have made the sibling: a write that
    /// failed may have created it, and nothing else has its name.
    pub(crate) fn discard(&self, guest: &mut dyn GuestFiles) {
        guest.to_the_end();
        let _removed = remove(guest, &self.temporary, false);
    }
}
