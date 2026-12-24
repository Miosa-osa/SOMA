//! Whether the disk has room for a Suspension, asked before the guest is told to suspend.
//!
//! The members are staged in the clear and stay until all of them are sealed beside them, so both
//! are on the disk at once. Staging and sealing leave out every chunk of zeros and write every
//! other one whole, so a head is counted by the chunks in which its file holds data: neither its
//! declared size nor its block count says what will be written. Guest memory is counted whole,
//! because nothing cheap tells which of its pages are zero.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use super::super::{artifacts, error::SnapshotError, sparse};

/// The machine state, the header, and what the filesystem keeps of its own about the members.
const OVERHEAD: u64 = 32 << 20;

/// What a suspension writes to the filesystem its members are staged on.
pub(super) struct Room<'a> {
    pub ram_bytes: u64,
    /// The private head and its length.
    pub head: Option<(&'a File, u64)>,
}

impl Room<'_> {
    /// Checks that the members fit in `available` bytes of the filesystem holding `staging`.
    ///
    /// The room is what was free when the caller looked, and is not reserved.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotError::NoRoom`] with what they need when they may not fit.
    pub(super) fn check(&self, staging: &Path, available: u64) -> Result<(), SnapshotError> {
        let occupied = self
            .head
            .map_or(0, |(head, length)| sparse::occupied_bytes(head, length));
        // Only a head that would not fit twice is worth asking the filesystem about.
        let copied = self.bytes(occupied, 2);
        let needed = match self.head {
            Some((head, _)) if copied > available && clones(head, staging) => {
                self.bytes(occupied, 1)
            }
            _ => copied,
        };
        if needed > available {
            return Err(SnapshotError::NoRoom { needed, available });
        }
        Ok(())
    }

    /// Everything written, when a head that holds `held` bytes is written `times` times.
    fn bytes(&self, held: u64, times: u64) -> u64 {
        // The guest flushes its dirty pages before it parks, which reach the head and then the
        // members. Its kernel lets a fifth of its memory be dirty, and a quarter where the agent
        // sets the limit; the guest may raise either, so this is an allowance and no bound.
        let unflushed = if self.head.is_some() {
            self.ram_bytes / 4
        } else {
            0
        };
        self.ram_bytes
            .saturating_mul(2)
            .saturating_add(held.saturating_mul(times))
            .saturating_add(unflushed.saturating_mul(times + 1))
            .saturating_add(OVERHEAD)
    }
}

/// Whether staging shares the head's extents, learned by doing it into a file without a name.
///
/// A filesystem that cannot make such a file is taken for one that copies.
fn clones(head: &File, staging: &Path) -> bool {
    OpenOptions::new()
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE)
        .open(staging)
        .is_ok_and(|probe| artifacts::clone_extents(&probe, head))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::FileExt as _;

    use super::*;

    const MIB: u64 = 1 << 20;

    /// The declared size was counted, so a host with less than twice that free refused every
    /// suspension, however little the sandbox had written.
    #[test]
    fn a_head_is_counted_by_what_it_holds_and_not_by_its_size() {
        let staging = tempfile::tempdir().expect("staging");
        let head = tempfile::tempfile().expect("head");
        let length = 10 << 30;
        head.set_len(length).expect("a sparse disk");
        // One block each, of which the seal writes the whole chunk.
        for offset in [0, 3 << 30, length - 4096] {
            head.write_all_at(&[1; 4096], offset).expect("a block");
        }
        assert_eq!(sparse::occupied_bytes(&head, length), 3 * MIB);
        let room = Room {
            ram_bytes: 16 * MIB,
            head: Some((&head, length)),
        };
        let available = 100 * MIB;
        room.check(staging.path(), available).expect("it fits");

        let data = vec![1; 100 << 20];
        head.write_all_at(&data, 5 << 30).expect("more than fits");
        let refused = room.check(staging.path(), available).expect_err("no room");
        assert!(
            matches!(refused, SnapshotError::NoRoom { needed, .. } if needed > 165 * MIB),
            "{refused}"
        );
    }
}
