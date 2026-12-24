//! The private directory a capture is written into before its checkpoint is published.
//!
//! It holds a sandbox's memory and disks in the clear, so nothing may stay in one whose owner is
//! gone. A stage is held by an exclusive lock on its directory for as long as its capture lives,
//! and the kernel lets go of that lock however the capture ends. A stage whose lock can be taken
//! therefore belongs to nobody, and the next capture or the next runtime that opens removes it.

use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use crate::{CheckpointFailure, CheckpointReceipt};

use super::{
    MEMORY, OVERLAY, RECEIPT, STATE, VOLUME, configured_root, rename_new, seal, sync_directory,
};

const PREFIX: &str = ".staging-";
/// What follows [`PREFIX`] once a stage is being removed: no capture publishes from this name.
const REMOVING: &str = "removing-";

pub(super) struct Stage {
    pub(super) path: PathBuf,
    // The exclusive lock lives as long as this descriptor, which is dropped after the removal.
    _lock: File,
}

impl Stage {
    /// Creates a stage of its own in `root`, after removing the ones nobody holds any more.
    pub(super) fn create(root: &Path) -> Result<Self, CheckpointFailure> {
        // A stage is created, and an abandoned one is removed, under the root's own lock, so none
        // is seen between its creation and its lock.
        let _gate = remove_abandoned(root).map_err(|_| CheckpointFailure::Storage)?;
        let suffix = u128::from_be_bytes(super::super::identity::fresh16());
        let path = root.join(format!("{PREFIX}{suffix:032x}"));
        DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| CheckpointFailure::Storage)?;
        let Some(lock) = hold(&path) else {
            let _ignored = fs::remove_dir(&path);
            return Err(CheckpointFailure::Storage);
        };
        Ok(Self { path, _lock: lock })
    }

    pub(super) fn open(&self, name: &str) -> Result<File, CheckpointFailure> {
        OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(self.path.join(name))
            .map_err(|_| CheckpointFailure::Storage)
    }

    pub(super) fn publish(
        self,
        root: &Path,
        path: &Path,
        receipt: &CheckpointReceipt,
    ) -> Result<(), CheckpointFailure> {
        let bytes = serde_json::to_vec(receipt).map_err(|_| CheckpointFailure::Storage)?;
        let mut file = self.open(RECEIPT)?;
        file.write_all(&bytes)
            .map_err(|_| CheckpointFailure::Storage)?;
        seal::sync_artifacts(&self.path)?;
        rename_new(&self.path, path)?;
        sync_directory(root)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ignored = remove(&self.path);
    }
}

/// Removes what captures that were killed left on this host's checkpoint root, if it has one.
///
/// Nothing waits on this, so a failure is named on the log and the next capture tries again.
pub(crate) fn sweep_captures() {
    let swept = match configured_root() {
        Ok(root) => remove_abandoned(&root).map(drop),
        Err(_) => return,
    };
    if let Err(error) = swept {
        eprintln!("soma: interrupted checkpoint captures could not be removed: {error}");
    }
}

/// Removes every capture stage in `root` that nobody holds, and returns the lock on `root` under
/// which it did. One that cannot be removed is named on the log and does not stop a capture.
fn remove_abandoned(root: &Path) -> std::io::Result<File> {
    let gate = File::open(root)?;
    gate.lock()?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(is_capture) {
            continue;
        }
        let path = entry.path();
        if let Some(_abandoned) = hold(&path)
            && let Err(error) = retire(&path)
        {
            eprintln!("soma: an interrupted checkpoint capture stays on disk: {error}");
        }
    }
    Ok(gate)
}

/// Whether `name` is a capture's, or was until its removal began; an import's stage outlives its
/// request and has its own limits.
fn is_capture(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|suffix| {
        let suffix = suffix.strip_prefix(REMOVING).unwrap_or(suffix);
        suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// Takes the lock on the stage at `path`, unless its capture is alive.
fn hold(path: &Path) -> Option<File> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    directory.try_lock().ok()?;
    Some(directory)
}

/// Takes an abandoned stage's name away and then removes it.
///
/// A machine host of an earlier build holds no lock and may still be capturing into it. It
/// publishes by renaming this name, whatever is in the directory, so its publication either comes
/// first and is left whole, or finds nothing to rename and fails.
fn retire(stage: &Path) -> std::io::Result<()> {
    let name = stage.file_name().and_then(|name| name.to_str());
    let suffix = name.and_then(|name| name.strip_prefix(PREFIX));
    let Some(suffix) = suffix.filter(|suffix| !suffix.starts_with(REMOVING)) else {
        return remove(stage);
    };
    let retired = stage.with_file_name(format!("{PREFIX}{REMOVING}{suffix}"));
    match fs::rename(stage, &retired) {
        Ok(()) => remove(&retired),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Removes every name a capture writes and then the stage, which a publication renamed away.
fn remove(stage: &Path) -> std::io::Result<()> {
    let gone = |result: std::io::Result<()>| match result {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    for name in [RECEIPT, STATE, MEMORY, OVERLAY, VOLUME] {
        gone(fs::remove_file(stage.join(name)))?;
    }
    gone(fs::remove_dir(stage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_removes_what_a_killed_one_left_and_nothing_that_is_held() {
        let root = tempfile::tempdir().expect("root");
        let live = Stage::create(root.path()).expect("a live capture");
        live.open(MEMORY).expect("its memory");
        // What a kill leaves: the files, and nobody with the lock.
        let killed = root.path().join(format!("{PREFIX}{:032x}", 1));
        let import = root.path().join(format!("{PREFIX}import-{:032x}", 1));
        for stage in [&killed, &import] {
            fs::create_dir(stage).expect("stage");
            fs::write(stage.join(MEMORY), b"guest memory").expect("memory");
        }

        let next = Stage::create(root.path()).expect("the next capture");

        assert!(!killed.exists());
        assert!(live.path.join(MEMORY).exists() && next.path.exists());
        assert!(import.join(MEMORY).exists());
        let path = live.path.clone();
        drop(live);
        assert!(!path.exists());
    }

    /// Its files went one by one under the name an older machine host publishes from, which then
    /// published what was left of them, without a receipt, and answered success.
    #[test]
    fn a_stage_whose_removal_has_begun_cannot_be_published() {
        let root = tempfile::tempdir().expect("root");
        let stage = root.path().join(format!("{PREFIX}{:032x}", 1));
        fs::create_dir(&stage).expect("stage");
        fs::write(stage.join(RECEIPT), b"{}").expect("receipt");
        // Holds the removal up after the receipt is gone, as freeing a large member does.
        fs::create_dir(stage.join(MEMORY)).expect("in the way");

        drop(remove_abandoned(root.path()).expect("swept"));
        rename_new(&stage, &root.path().join("instance.operation")).expect_err("nothing there");

        let retired = root.path().join(format!("{PREFIX}{REMOVING}{:032x}", 1));
        fs::remove_dir(retired.join(MEMORY)).expect("out of the way");
        drop(remove_abandoned(root.path()).expect("swept again"));
        assert!(!retired.exists());
    }
}
