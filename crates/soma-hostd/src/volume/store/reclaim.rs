//! What a destroyed volume leaves behind, and its removal (SOMA#246).
//!
//! A destroy writes `DestroyEnd` once the file and its key are gone. From then on the volume owes
//! nothing: the store rebuilds its state from sidecars, and the only reader of the write-ahead
//! records addresses a live volume. So its records and its key's directory go with it, and a
//! store that opens after a stop between the two removes them then.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use crate::VolumeId;

use super::super::keyring::KEYS_DIR;
use super::super::record::{VolumeRecord, VolumeRecordKind};
use super::super::sidecar::VolumeSidecar;
use super::DirectoryVolumes;

impl DirectoryVolumes {
    /// Removes the records and the key directory of a volume whose destroy ended.
    ///
    /// A failure leaves them for the next open to remove, so it is not an error of the destroy.
    pub(super) fn forget(&self, volume: VolumeId) {
        forget_records(&self.records, volume);
    }
}

/// Removes the records of every volume with no sidecar whose last record is `DestroyEnd`.
///
/// A volume whose last record is anything else stopped mid-operation and keeps its records; a
/// destroy among those is finished when the store opens, and a create was taken back before this.
pub(super) fn forget_ended(records: &Path, live: &BTreeMap<VolumeId, VolumeSidecar>) {
    for volume in recorded(records) {
        if !live.contains_key(&volume)
            && last_record(&records.join(volume.hex())) == Some(VolumeRecordKind::DestroyEnd)
        {
            forget_records(records, volume);
        }
    }
}

/// Every volume that still has records.
pub(super) fn recorded(records: &Path) -> Vec<VolumeId> {
    fs::read_dir(records)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| VolumeId::from_hex(entry.file_name().to_str()?).ok())
        .collect()
}

/// The last whole record of one volume.
///
/// A record a crash cut short states nothing, because the step it stood for was not taken yet or
/// can be repeated, so the one before it is still where the volume stands.
pub(super) fn last_record(directory: &Path) -> Option<VolumeRecordKind> {
    record_paths(directory)?.iter().rev().find_map(kind_of)
}

/// Whether `directory` records a create that began and nothing after it.
///
/// Every record file since the last completed destroy has to be a whole `CreateBegin`: data is
/// removed on the strength of this, so a record that cannot be read, or one that says the volume
/// was once complete, answers no.
pub(super) fn only_began(directory: &Path) -> bool {
    let Some(kinds) = record_paths(directory)
        .and_then(|paths| paths.iter().map(kind_of).collect::<Option<Vec<_>>>())
    else {
        return false;
    };
    let since = kinds
        .iter()
        .rposition(|kind| *kind == VolumeRecordKind::DestroyEnd)
        .map_or(0, |end| end + 1);
    since < kinds.len()
        && kinds[since..]
            .iter()
            .all(|kind| *kind == VolumeRecordKind::CreateBegin)
}

fn record_paths(directory: &Path) -> Option<Vec<PathBuf>> {
    let mut paths = fs::read_dir(directory)
        .ok()?
        .map(|entry| Some(entry.ok()?.path()))
        .collect::<Option<Vec<_>>>()?;
    paths.sort_unstable();
    Some(paths)
}

fn kind_of(path: &PathBuf) -> Option<VolumeRecordKind> {
    VolumeRecord::decode(&fs::read(path).ok()?).map(|record| record.kind)
}

pub(super) fn forget_records(records: &Path, volume: VolumeId) {
    let _ = fs::remove_dir_all(records.join(volume.hex()));
    // Only an empty key directory is removed: a key file still in it is a key nobody destroyed.
    let _ = fs::remove_dir(records.join(KEYS_DIR).join(volume.hex()));
}
