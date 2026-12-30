//! What the guest did around a capture, noted beside the published checkpoint.
//!
//! It is an extended attribute of the published directory like the tenant, and no part of the
//! receipt: the receipt is the identity a transfer and a discard are authorized by, and a build
//! that does not know this would refuse one with a field more. So the note does not travel with
//! an export, and a checkpoint that lost it is as good as any other.

use std::path::Path;

use rustix::{
    fs::{XattrFlags, fgetxattr, fsetxattr},
    io::Errno,
};
use soma::{CheckpointGuest, InstanceId, OperationId};

use super::{configured_root, tenant};

const ATTRIBUTE: &str = "user.soma.guest";
/// Several times the longest note.
const MAX_BYTES: usize = 512;

/// Notes what the guest did on a stage that is about to be published.
pub(super) fn keep(stage: &Path, guest: CheckpointGuest) {
    let kept = || -> std::io::Result<()> {
        let directory = tenant::open(stage)?.ok_or(Errno::NOENT)?;
        let note = serde_json::to_vec(&guest)?;
        Ok(fsetxattr(
            &directory,
            ATTRIBUTE,
            &note,
            XattrFlags::empty(),
        )?)
    };
    if let Err(error) = kept() {
        eprintln!("soma: what the guest did around a checkpoint is not kept: {error}");
    }
}

/// What was noted beside `checkpoint` of `instance`, or that nothing is known.
pub(crate) fn guest_of(instance: &InstanceId, checkpoint: &OperationId) -> CheckpointGuest {
    let name = format!("{}.{}", instance.as_str(), checkpoint.as_str());
    configured_root()
        .ok()
        .and_then(|root| read(&root.join(name)))
        .unwrap_or(CheckpointGuest::UNKNOWN)
}

fn read(published: &Path) -> Option<CheckpointGuest> {
    let directory = tenant::open(published).ok()??;
    let mut note = [0_u8; MAX_BYTES];
    let length = fgetxattr(&directory, ATTRIBUTE, &mut note).ok()?;
    serde_json::from_slice(&note[..length]).ok()
}

#[cfg(test)]
mod tests {
    use soma::{CheckpointFlush, CheckpointPrograms};

    use super::*;

    #[test]
    fn a_note_is_read_back_and_one_of_another_build_is_none() {
        let stage = tempfile::tempdir().expect("stage");
        assert_eq!(read(stage.path()), None);
        let guest = CheckpointGuest {
            programs: CheckpointPrograms::Frozen,
            stopped_ms: Some(41),
            flush: CheckpointFlush::Written,
        };
        keep(stage.path(), guest);
        assert_eq!(read(stage.path()), Some(guest));

        let directory = tenant::open(stage.path()).expect("open").expect("there");
        let later = br#"{"programs":"slowed","flush":"written"}"#;
        fsetxattr(&directory, ATTRIBUTE, later, XattrFlags::empty()).expect("set");
        assert_eq!(read(stage.path()), None);
    }
}
