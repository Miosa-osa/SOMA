//! A file being written beside its target, published by one rename once it is whole.
//!
//! A JSON write fills its sibling in one call; an upload fills it as the body arrives, one
//! transfer at a time, with the network between them. Both publish the same way: the sibling is
//! made with its mode, filled, and renamed over the target, so a reader sees the old file or the
//! new one, and a write that stops part way leaves the target as it was once its sibling is
//! discarded.
//!
//! A target that is a symbolic link is the exception, because a rename would replace the link and
//! leave the file it names as it was. The sibling is then copied into that file, which is not
//! atomic, but starts only once the whole content is in the guest.
//!
//! So is a file that will not be readable for everyone. The sibling belongs to the guest agent's
//! user, and the guest neither reports an owner nor sets one, so a rename would lock the file's
//! owner out of it.

use soma::{FileAnswer, FileKind, FileOperation, FileRefusal};

use super::{
    GuestFiles, Stop, abandoned, ask, bytes, make_directory, remove, rename, set_mode, stat,
    transfer::{TRANSFER, read_range, temporary_name, write_ranges},
};
use crate::runner::files::path::GuestPath;

/// The mode a file gets when the call names none and there is no file to take it from.
const DEFAULT_FILE_MODE: u32 = 0o644;

/// The mode of a sibling that is copied and never published itself. The guest does not say what
/// mode the file behind a link has.
const COPIED_MODE: u32 = 0o600;

/// The mode bit that lets every user of the guest read a file.
const READABLE_FOR_ALL: u32 = 0o004;

/// How the sibling's bytes come to the target.
#[derive(Clone, Copy, Debug)]
enum Publish {
    /// The sibling is renamed over it.
    Rename,
    /// They are copied into the file the target is or names, which gets this mode if one was asked for.
    Through(Option<u32>),
}

/// One sibling being filled.
#[derive(Clone, Debug)]
pub(crate) struct Staged {
    temporary: GuestPath,
    target: GuestPath,
    publish: Publish,
    mode: u32,
    /// Whether the sibling is there, empty and with its mode.
    made: bool,
    /// How much of the sibling is filled.
    written: u64,
}

impl Staged {
    /// Makes the target's directory and names the sibling the bytes will fill.
    ///
    /// The file gets `mode`, or else the one of the file it replaces. A link has to name a file that
    /// can be written to.
    pub(crate) fn begin(
        guest: &mut dyn GuestFiles,
        target: GuestPath,
        mode: Option<u32>,
    ) -> Result<Self, Stop> {
        let (publish, usual, parent_exists) = match stat(guest, &target) {
            Ok(found) => match found.kind {
                FileKind::File if mode.unwrap_or(found.mode) & READABLE_FOR_ALL == 0 => {
                    (Publish::Through(mode), COPIED_MODE, true)
                }
                FileKind::File => (Publish::Rename, found.mode, true),
                FileKind::Directory => return Err(Stop::Refused(FileRefusal::WrongKind)),
                // A link, or a device or the like, which the guest refuses to open as a file.
                FileKind::Other => {
                    open_for_writing(guest, &target)?;
                    (Publish::Through(mode), COPIED_MODE, true)
                }
            },
            Err(Stop::Refused(FileRefusal::NotFound)) => {
                (Publish::Rename, DEFAULT_FILE_MODE, false)
            }
            Err(stop) => return Err(stop),
        };
        if !parent_exists {
            make_directory(guest, &target.parent())?;
        }
        Ok(Self {
            temporary: target.sibling(&temporary_name()),
            target,
            publish,
            mode: mode.unwrap_or(usual),
            made: false,
            written: 0,
        })
    }

    /// Adds `bytes` to the end of the sibling.
    pub(crate) fn append(&mut self, guest: &mut dyn GuestFiles, bytes: &[u8]) -> Result<(), Stop> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.made && self.mode & READABLE_FOR_ALL != 0 {
            // World-readable files need no private pre-create step: create and write the first
            // transfer in one guest call, then adjust the mode only when it differs from 0o644.
            let mut swept = false;
            match write_ranges(guest, &self.temporary, &mut self.written, bytes, true) {
                Ok(()) => {}
                Err(Stop::Refused(FileRefusal::Failed))
                    if self.written == 0 && self.reclaim_abandoned(guest)? =>
                {
                    swept = true;
                    write_ranges(guest, &self.temporary, &mut self.written, bytes, true)?;
                }
                Err(stop) => return Err(stop),
            }
            if self.mode != DEFAULT_FILE_MODE {
                set_mode(guest, &self.temporary, self.mode)?;
            }
            self.made = true;
            if !swept {
                self.sweep_abandoned(guest)?;
            }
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
            if self.mode != DEFAULT_FILE_MODE {
                set_mode(guest, &self.temporary, self.mode)?;
            }
            self.made = true;
            // First of all, so that a write to a full disk gets their space.
            self.sweep_abandoned(guest)?;
        }
        Ok(())
    }

    /// Removes abandoned siblings in the target's directory when that directory is due a sweep.
    fn sweep_abandoned(&self, guest: &mut dyn GuestFiles) -> Result<(), Stop> {
        let parent = self.temporary.parent();
        if !guest.should_sweep_abandoned(&parent) {
            return Ok(());
        }
        match abandoned::remove_beside(guest, &self.temporary) {
            Ok(sweep) => {
                guest.mark_abandoned_swept(&parent, !sweep.remaining);
                Ok(())
            }
            // A backend failure (dead sandbox or disconnected caller) stops the write rather than
            // continuing to rename; any guest refusal leaves the write unaffected.
            Err(Stop::Failed(failure)) => Err(Stop::Failed(failure)),
            Err(_) => {
                guest.mark_abandoned_swept(&parent, false);
                Ok(())
            }
        }
    }

    /// Reclaims abandoned siblings after a refused initial fast-path write (such as a full disk),
    /// bypassing the sweep cooldown; returns `true` if at least one sibling was removed.
    fn reclaim_abandoned(&self, guest: &mut dyn GuestFiles) -> Result<bool, Stop> {
        let parent = self.temporary.parent();
        match abandoned::remove_beside(guest, &self.temporary) {
            Ok(sweep) => {
                guest.mark_abandoned_swept(&parent, !sweep.remaining);
                Ok(sweep.removed > 0)
            }
            Err(Stop::Failed(failure)) => Err(Stop::Failed(failure)),
            Err(_) => Ok(false),
        }
    }

    /// Renames the sibling over the target, the one step that changes it, or copies it through the
    /// link there; returns the file's size.
    pub(crate) fn publish(&self, guest: &mut dyn GuestFiles) -> Result<u64, Stop> {
        match self.publish {
            Publish::Rename => rename(guest, &self.temporary, &self.target)?,
            Publish::Through(mode) => self.copy_through(guest, mode)?,
        }
        Ok(self.written)
    }

    fn copy_through(&self, guest: &mut dyn GuestFiles, mode: Option<u32>) -> Result<(), Stop> {
        open_for_writing(guest, &self.target)?;
        if let Some(mode) = mode {
            set_mode(guest, &self.target, mode)?;
        }
        // Begun, it is finished, also for a client that went away: half a file is worse than one.
        guest.to_the_end();
        let mut copied = 0;
        loop {
            let left = usize::try_from(self.written - copied).unwrap_or(usize::MAX);
            let (part, _end) = read_range(guest, &self.temporary, copied, left.min(TRANSFER))?;
            // Another process may have changed the sibling, so what it gives is not trusted to add
            // up: each part is within what is left, and a part of nothing ends the copy.
            if part.len() > left || (part.is_empty() && left > 0) {
                return Err(Stop::Unexpected);
            }
            let offset = copied;
            copied += part.len() as u64;
            let through = FileOperation::WriteRange {
                path: bytes(&self.target),
                offset,
                create: false,
                shorten: part.len() == left,
                bytes: part,
            };
            let FileAnswer::Written { .. } = ask(guest, through)? else {
                return Err(Stop::Unexpected);
            };
            if copied >= self.written {
                break;
            }
        }
        self.discard(guest);
        Ok(())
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

/// Opens the file at `path` as every write does and writes nothing, so that one that is not there or
/// cannot be written to is refused with its cause and unchanged.
fn open_for_writing(guest: &mut dyn GuestFiles, path: &GuestPath) -> Result<(), Stop> {
    write_ranges(guest, path, &mut 0, &[], false)
}
