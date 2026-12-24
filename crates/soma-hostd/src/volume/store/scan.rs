//! What a store finds on its volume root when it opens.
//!
//! A volume directory whose sidecar cannot be read still holds somebody's data, and nothing here
//! can say whose. It stays where it is, outside the index, and [`DirectoryVolumes::occupied`]
//! keeps every create and every destroy away from it until the sidecar reads again.

use std::{collections::BTreeMap, fs, io, path::Path};

use super::{DirectoryVolumes, SIDECAR_FILE, VolumeKeys, VolumeSidecar, reclaim};
use crate::VolumeId;

/// The intent beside a volume copied from a checkpoint, which is published whole.
pub(super) const ORIGIN: &str = "checkpoint-origin";

/// Every volume whose sidecar was read, and why each other volume directory's was not.
#[derive(Default)]
pub(super) struct Scan {
    pub(super) volumes: BTreeMap<VolumeId, VolumeSidecar>,
    pub(super) unreadable: Vec<(VolumeId, String)>,
}

pub(super) fn scan(root: &Path, encrypted: bool) -> io::Result<Scan> {
    let mut found = Scan::default();
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if !encrypted && error.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let Some(volume) = entry
            .file_name()
            .to_str()
            .and_then(|name| VolumeId::from_hex(name).ok())
        else {
            #[cfg(target_os = "linux")]
            if encrypted {
                super::checkpoint::remove_interrupted_stage(&entry)?;
            }
            continue;
        };
        match read(&entry.path(), volume) {
            Ok(sidecar) => {
                found.volumes.insert(volume, sidecar);
            }
            Err(reason) => found.unreadable.push((volume, reason)),
        }
    }
    Ok(found)
}

fn read(directory: &Path, volume: VolumeId) -> Result<VolumeSidecar, String> {
    let bytes = fs::read(directory.join(SIDECAR_FILE)).map_err(|error| error.to_string())?;
    let sidecar = VolumeSidecar::decode(&bytes).map_err(|error| error.to_string())?;
    if sidecar.volume == volume {
        Ok(sidecar)
    } else {
        Err("it names another volume".to_owned())
    }
}

/// Takes back every create a stop interrupted, before the volumes are read.
///
/// Its caller was never answered and no machine was given the volume, so nothing of a tenant is
/// in it. Left there, its sidecar named a volume with no filesystem, which no attach could use
/// and no owner was recorded for. A copied volume was published whole, and the repeat of its
/// request finishes it. One whose origin could not be looked up may be such a copy, so it stays.
pub(super) fn undo_unfinished_creates(root: &Path, records: &Path, keys: &dyn VolumeKeys) {
    for volume in reclaim::recorded(records) {
        if reclaim::only_began(&records.join(volume.hex()))
            && matches!(root.join(volume.hex()).join(ORIGIN).try_exists(), Ok(false))
        {
            undo_create(root, records, keys, volume);
        }
    }
}

/// Removes the directory, the key and then the records of a create that did not end.
///
/// The records go last and only when the rest is gone, because they are what the next open knows
/// an unfinished create by.
pub(super) fn undo_create(root: &Path, records: &Path, keys: &dyn VolumeKeys, volume: VolumeId) {
    match fs::remove_dir_all(root.join(volume.hex())) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return,
        _ => {}
    }
    #[cfg(unix)]
    if fs::File::open(root)
        .and_then(|root| root.sync_all())
        .is_err()
    {
        return;
    }
    if keys.destroy(volume).is_ok() {
        reclaim::forget_records(records, volume);
    }
}

impl DirectoryVolumes {
    /// Whether anything is at the volume's path, or this process could not find out.
    pub(super) fn occupied(&self, volume: VolumeId) -> bool {
        !matches!(
            fs::symlink_metadata(self.directory(volume)),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        )
    }

    /// Names on the daemon's log every volume the scan could not read and nothing has removed.
    pub(super) fn report_unreadable(&self, unreadable: &[(VolumeId, String)]) {
        for (volume, reason) in unreadable {
            if self.occupied(*volume) {
                eprintln!(
                    "soma-hostd: volume {} is kept and served to nobody: its {SIDECAR_FILE} cannot be read: {reason}",
                    volume.hex()
                );
            }
        }
    }
}
