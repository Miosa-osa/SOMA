//! Whether the checkpoint root has room for one more capture.

use std::path::Path;

use soma::{InstanceId, OperationId};

use super::{configured_root, free_bytes, stage::remove_abandoned};
use crate::CheckpointFailure;

/// Free space a capture leaves on the checkpoint root, for the other sandboxes of the host.
const RESERVE_BYTES: u64 = 4 << 30;

/// Refuses a new capture that would leave the checkpoint root less than [`RESERVE_BYTES`] free.
///
/// It is asked before the guest is touched. A capture already published is only read back.
pub(in crate::backend::kvm) fn require_room(
    instance: &InstanceId,
    operation: &OperationId,
    memory_mib: u64,
) -> Result<(), CheckpointFailure> {
    let root = configured_root()?;
    let published = root.join(format!("{}.{}", instance.as_str(), operation.as_str()));
    if published.exists() {
        return Ok(());
    }
    room_for(&root, memory_mib.saturating_mul(1024 * 1024))
}

/// The disks are clones that share their blocks with the live ones, or go into the reserve.
fn room_for(root: &Path, memory_bytes: u64) -> Result<(), CheckpointFailure> {
    let needed = memory_bytes.saturating_add(RESERVE_BYTES);
    if free_bytes(root)? >= needed {
        return Ok(());
    }
    // What killed captures left may be all that is in the way, and no refused one removes it.
    remove_abandoned(root).map_err(|_| CheckpointFailure::Storage)?;
    let free = free_bytes(root)?;
    if free >= needed {
        return Ok(());
    }
    eprintln!("soma: checkpoint refused: it needs {needed} bytes free on its root, of {free}");
    Err(CheckpointFailure::Storage)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A tenant that kept capturing filled the root, and no other sandbox could be saved.
    #[test]
    fn a_capture_the_root_has_no_room_for_is_refused() {
        let root = tempfile::tempdir().expect("root");
        let killed = root.path().join(format!(".staging-{:032x}", 1));
        fs::create_dir(&killed).expect("a killed capture");
        let free = free_bytes(root.path()).expect("free");

        // It fits, and would leave half of the reserve.
        let memory = free.saturating_sub(RESERVE_BYTES / 2);
        assert_eq!(
            room_for(root.path(), memory),
            Err(CheckpointFailure::Storage)
        );
        assert!(!killed.exists(), "the room it takes was looked for");
    }
}
