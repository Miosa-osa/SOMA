//! Durable `fsync` sealing for published checkpoints.
//!
//! Local checkpoint creation returns as soon as the staging directory is atomically renamed into
//! place (immediately visible in page cache to any local `fork` or `restore`) and runs `sync_all`
//! asynchronously in the background. Off-host export calls [`sync_published_dir`] synchronously
//! before streaming artifacts off the host.

use std::{
    fs::File,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use crate::CheckpointFailure;

use super::{MEMORY, OVERLAY, RECEIPT, STATE, VOLUME, sync_directory};

/// Syncs every present checkpoint artifact, the published directory, and the checkpoint root.
pub(super) fn sync_published_dir(published: &Path, root: &Path) -> Result<(), CheckpointFailure> {
    for name in [STATE, MEMORY, OVERLAY, VOLUME, RECEIPT] {
        match File::open(published.join(name)) {
            Ok(file) => file.sync_all().map_err(|_| CheckpointFailure::Storage)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(CheckpointFailure::Storage),
        }
    }
    sync_directory(published)?;
    sync_directory(root)
}

/// Spawns a detached thread to durably seal a newly published checkpoint without delaying the
/// local checkpoint response.
pub(super) fn spawn_async_seal(published: PathBuf, root: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("soma-ckpt-seal".into())
        .spawn(move || {
            let _ = sync_published_dir(&published, &root);
        });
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
