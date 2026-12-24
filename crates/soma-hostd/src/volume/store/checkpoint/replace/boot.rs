//! Discard a staged replacement whose restore cannot be running any more.
//!
//! A stage keeps every other change of its volume waiting, and only its own restore, or whoever
//! holds that restore's record, may end it. A reboot can clear those records. It also ends every
//! process, so a stage made under an earlier boot has no worker and no launch behind it, and that
//! is the one thing this store can prove on its own.

use std::{
    fs,
    io::{ErrorKind, Read as _},
    path::Path,
};

use super::{
    DirectoryVolumes, IO_FAILURE, Intent, Staging, VolumeError, file::private_file,
    interruption::record,
};
use crate::{VolumeId, volume::store::workspace::holds_stage};

/// The boot a stage was made under, or was first seen under when an older build made it.
const BOOT: &str = "staged-boot";
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
const MAX_BOOT: u64 = 64;

/// This boot's identity, or nothing when the kernel does not say, which proves nothing.
fn current() -> Option<Vec<u8>> {
    let id = fs::read(BOOT_ID).ok()?;
    let id = id.trim_ascii();
    (!id.is_empty() && id.len() as u64 <= MAX_BOOT).then(|| id.to_vec())
}

/// Writes this boot into a stage before it is published.
pub(super) fn stamp(pending: &Staging) -> Result<(), VolumeError> {
    current().map_or(Ok(()), |boot| pending.write(BOOT, &boot))
}

fn stamped(restore: &Path) -> Result<Option<Vec<u8>>, VolumeError> {
    let marker = restore.join(BOOT);
    match fs::symlink_metadata(&marker) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() && (1..=MAX_BOOT).contains(&meta.len()) => {}
        _ => return Err(IO_FAILURE),
    }
    let mut boot = Vec::new();
    private_file(&marker, false)?
        .take(MAX_BOOT)
        .read_to_end(&mut boot)
        .map_err(|_| IO_FAILURE)?;
    Ok(Some(boot))
}

impl DirectoryVolumes {
    /// Discards, before the store serves anything, every stage made under an earlier boot.
    ///
    /// Only the replacement goes, a copy of a checkpoint no worker was ever answered with, and
    /// only while the volume still is the file and the revision it was staged over. A stage that
    /// does not satisfy that stays, and keeps its volume busy as before.
    pub(in crate::volume::store) fn discard_stages_of_earlier_boots(&self) {
        let Some(boot) = current().filter(|_| self.encrypted) else {
            return;
        };
        let volumes: Vec<VolumeId> = match self.turn(&[], &[]) {
            Ok(state) => state.keys().copied().collect(),
            Err(_) => return,
        };
        for volume in volumes {
            if let Err(error) = self.discard_dead_stages(volume, &boot) {
                eprintln!(
                    "soma-hostd: a staged restore of volume {} was kept: {error}",
                    volume.hex()
                );
            }
        }
    }

    fn discard_dead_stages(&self, volume: VolumeId, boot: &[u8]) -> Result<(), VolumeError> {
        for (operation, restore) in self.workspace_restores(volume)? {
            if !holds_stage(&restore)? {
                continue;
            }
            match stamped(&restore)? {
                // An older build made it, so the next boot is the first that proves it dead.
                None => record(self, &restore, BOOT, boot)?,
                Some(made) if made == boot => {}
                Some(_) => {
                    let mut state = self.turn(&[volume], &[])?;
                    let owner = state
                        .get(&volume)
                        .cloned()
                        .ok_or(VolumeError::Missing("no sidecar names this volume"))?;
                    let intent = Intent::recorded(&restore)?;
                    self.revert(&mut state, owner, operation, intent)?;
                }
            }
        }
        Ok(())
    }
}
