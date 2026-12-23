//! Durable `fsync` sealing for checkpoints.
//!
//! A receipt promises a checkpoint its caller may rely on after releasing the Instance, so every
//! artifact is synced before the rename that publishes it and the rename is synced before the
//! receipt is answered. A sync that fails fails the checkpoint.

use std::{fs::File, io::ErrorKind, path::Path};

use crate::CheckpointFailure;

use super::{MEMORY, OVERLAY, RECEIPT, STATE, VOLUME, sync_directory};

/// Syncs every present checkpoint artifact, the published directory, and the checkpoint root.
pub(super) fn sync_published_dir(published: &Path, root: &Path) -> Result<(), CheckpointFailure> {
    sync_artifacts(published)?;
    sync_directory(root)
}

/// Syncs every artifact present in `directory` and the directory itself.
pub(super) fn sync_artifacts(directory: &Path) -> Result<(), CheckpointFailure> {
    for name in [STATE, MEMORY, OVERLAY, VOLUME, RECEIPT] {
        match File::open(directory.join(name)) {
            Ok(file) => file.sync_all().map_err(|_| CheckpointFailure::Storage)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(CheckpointFailure::Storage),
        }
    }
    sync_directory(directory)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn sync_published_dir_tolerates_optional_artifacts_and_syncs_present_files() {
        let root = tempfile::tempdir().expect("root");
        let published = root.path().join("inst.ckpt");
        fs::create_dir(&published).expect("dir");
        fs::write(published.join(STATE), b"state").expect("state");
        fs::write(published.join(MEMORY), b"mem").expect("mem");
        fs::write(published.join(RECEIPT), b"{}").expect("receipt");

        sync_published_dir(&published, root.path()).expect("sync succeeds");
    }
}
