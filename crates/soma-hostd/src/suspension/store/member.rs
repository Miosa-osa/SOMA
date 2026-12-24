//! The files of one member, staged and sealed.

use std::fs::File;
use std::io::{BufReader, BufWriter, ErrorKind};
use std::path::Path;

use super::super::seal::{DataKey, SealError, open_member};
use super::super::{Header, Member, MemberRecord};
use super::StoreError;

/// The plaintext file a member is staged as, which is the snapshot codec's own name for it.
pub(super) const fn staged_name(member: Member) -> &'static str {
    match member {
        Member::Memory => "memory.raw",
        Member::Overlay => "overlay.raw",
        Member::State => "state.somasnap",
    }
}

pub(super) const fn sealed_name(member: Member) -> &'static str {
    match member {
        Member::Memory => "memory.sealed",
        Member::Overlay => "overlay.sealed",
        Member::State => "state.sealed",
    }
}

/// Decrypts one member into `target`, or only verifies it when it is the empty overlay of a
/// Generation with no writable storage, which has nothing to stage.
pub(super) fn open_one(
    key: &DataKey,
    header: &Header,
    (member, record): (Member, &MemberRecord),
    directory: &Path,
    target: &Path,
) -> Result<(), StoreError> {
    let sealed = File::open(directory.join(sealed_name(member))).map_err(|error| {
        // A Suspension is published with every member, so one that is not there was lost since.
        if error.kind() == ErrorKind::NotFound {
            StoreError::Seal(SealError::Truncated)
        } else {
            StoreError::Io(error)
        }
    })?;
    let mut sealed = BufReader::new(sealed);
    if member == Member::Overlay && record.bytes == 0 {
        return Ok(open_member(
            key,
            header.id,
            member,
            record,
            &mut sealed,
            &mut std::io::Cursor::new(Vec::new()),
        )?);
    }
    let mut out = BufWriter::new(File::create(target.join(staged_name(member)))?);
    open_member(key, header.id, member, record, &mut sealed, &mut out)?;
    let file = out
        .into_inner()
        .map_err(|error| StoreError::Io(error.into_error()))?;
    // A trailing run of zeros was skipped over, so the length is what makes it read back.
    file.set_len(record.bytes)?;
    file.sync_all()?;
    Ok(())
}
