//! Remove the disks earlier restores replaced, once no restore can still need them.

use std::fs;

use super::{DirectoryVolumes, IO_FAILURE, Staging, VolumeError, interruption::answered, sync};
use crate::{OperationId, VolumeId};

pub(super) const HISTORY_PREFIX: &str = ".restore-history-";

impl DirectoryVolumes {
    /// Moves out of `volume` what every answered or reverted restore but `staging` left behind.
    ///
    /// The caller holds the volume's turn and drops the answer, which unlinks the files, after it
    /// has given the turn back. A crash before that leaves a marked copy the next open removes.
    ///
    /// A restore the broker has not said it answered keeps its files, whatever has happened to
    /// the volume since: its previous disk may be the only copy of writes whose owner was never
    /// told that they were replaced.
    pub(super) fn retire_superseded_restores(
        &self,
        volume: VolumeId,
        staging: OperationId,
    ) -> Result<Option<Staging>, VolumeError> {
        let directory = self.directory(volume);
        let mut settled = Vec::new();
        for (operation, restore) in self.workspace_restores(volume)? {
            if operation != staging && answered(&restore)? {
                settled.push(restore);
            }
        }
        for entry in fs::read_dir(&directory).map_err(|_| IO_FAILURE)? {
            let entry = entry.map_err(|_| IO_FAILURE)?;
            let of_another = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_prefix(HISTORY_PREFIX)?.split_once('-'))
                .and_then(|(operation, _)| OperationId::from_hex(operation).ok())
                .is_some_and(|operation| operation != staging);
            if of_another && entry.file_type().map_err(|_| IO_FAILURE)?.is_dir() {
                settled.push(entry.path());
            }
        }
        if settled.is_empty() {
            return Ok(None);
        }
        let retired = Staging::new(&self.root)?;
        for restore in settled {
            let name = restore.file_name().ok_or(IO_FAILURE)?;
            fs::rename(&restore, retired.path.join(name)).map_err(|_| IO_FAILURE)?;
        }
        sync(&retired.path)?;
        sync(&directory)?;
        Ok(Some(retired))
    }
}
