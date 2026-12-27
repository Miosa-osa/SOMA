//! A file being written beside its target, published by one rename once it is whole.
//!
//! A JSON write fills its sibling in one call; an upload fills it as the body arrives, one
//! transfer at a time, with the network between them. Both publish the same way: the sibling is
//! made with its mode, filled, and renamed over the target, so a reader sees the old file or the
//! new one, and a write that stops part way leaves the target as it was once its sibling is
//! discarded.

use soma::{FileKind, FileRefusal};

use super::{
    GuestFiles, Stat, Stop, make_directory, remove, rename, set_mode, stat,
    transfer::{temporary_name, write_ranges},
};
use crate::runner::files::path::GuestPath;

/// The mode a file gets when the call names none and there is no file to take it from.
const DEFAULT_FILE_MODE: u32 = 0o644;

/// One sibling being filled.
#[derive(Clone, Debug)]
pub(crate) struct Staged {
    temporary: GuestPath,
    target: GuestPath,
    mode: u32,
    /// Whether the sibling is there, empty and with its mode.
    made: bool,
    /// How much of the sibling is filled.
    written: u64,
}

impl Staged {
    /// Makes the target's directory and names the sibling the bytes will fill.
    ///
    /// The file gets `mode`, or else the one of the file it replaces.
    pub(crate) fn begin(
        guest: &mut dyn GuestFiles,
        target: GuestPath,
        mode: Option<u32>,
    ) -> Result<Self, Stop> {
        let replaced = match stat(guest, &target) {
            Ok(Stat {
                kind: FileKind::Directory,
                ..
            }) => return Err(Stop::Refused(FileRefusal::WrongKind)),
            Ok(found) => (found.kind == FileKind::File).then_some(found.mode),
            Err(Stop::Refused(FileRefusal::NotFound)) => None,
            Err(stop) => return Err(stop),
        };
        make_directory(guest, &target.parent())?;
        Ok(Self {
            temporary: target.sibling(&temporary_name()),
            target,
            mode: mode.or(replaced).unwrap_or(DEFAULT_FILE_MODE),
            made: false,
            written: 0,
        })
    }

    /// Adds `bytes` to the end of the sibling.
    pub(crate) fn append(&mut self, guest: &mut dyn GuestFiles, bytes: &[u8]) -> Result<(), Stop> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.make(guest)?;
        write_ranges(guest, &self.temporary, &mut self.written, bytes, false)
    }

    /// Creates the sibling if it is not there yet, with its mode and no bytes.
    ///
    /// The mode is set before the first byte, so nobody it keeps out can read what is written.
    pub(crate) fn make(&mut self, guest: &mut dyn GuestFiles) -> Result<(), Stop> {
        if !self.made {
            write_ranges(guest, &self.temporary, &mut self.written, &[], true)?;
            set_mode(guest, &self.temporary, self.mode)?;
            self.made = true;
        }
        Ok(())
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
