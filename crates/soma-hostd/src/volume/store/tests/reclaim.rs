//! A destroyed volume owes nothing, so nothing of it is kept (SOMA#246).

use super::*;
use crate::volume::record::{VolumeRecord, VolumeRecordKind};

fn record_directory(directory: &tempfile::TempDir, volume_id: VolumeId) -> std::path::PathBuf {
    directory.path().join("records").join(volume_id.hex())
}

fn key_directory(directory: &tempfile::TempDir, volume_id: VolumeId) -> std::path::PathBuf {
    directory
        .path()
        .join("records")
        .join("keys")
        .join(volume_id.hex())
}

#[test]
fn a_destroy_leaves_no_records_and_no_key_directory() {
    let directory = tempfile::tempdir().expect("temp dir");
    let volumes = with_repairs(&directory, Box::new(CleanRepair));
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    volumes.destroy(volume(1), instance(9)).expect("destroys");

    assert!(
        !record_directory(&directory, volume(1)).exists(),
        "a destroyed volume's records were kept"
    );
    assert!(
        !key_directory(&directory, volume(1)).exists(),
        "a destroyed volume's key directory was kept"
    );
}

/// A host that stopped inside a destroy finishes it when it opens again: the records of one that
/// ended are removed, and one that had only unlinked the volume still erases its key.
#[test]
fn opening_finishes_an_interrupted_destroy() {
    let directory = tempfile::tempdir().expect("temp dir");
    for (volume_id, last) in [
        (volume(2), VolumeRecordKind::DestroyEnd),
        (volume(3), VolumeRecordKind::DestroyBegin),
        (volume(4), VolumeRecordKind::AttachEnd),
    ] {
        let records = record_directory(&directory, volume_id);
        std::fs::create_dir_all(&records).expect("record directory");
        std::fs::create_dir_all(key_directory(&directory, volume_id)).expect("key directory");
        if last != VolumeRecordKind::DestroyEnd {
            std::fs::write(key_directory(&directory, volume_id).join("dek"), b"sealed")
                .expect("key");
        }
        for (sequence, kind) in [
            VolumeRecordKind::CreateBegin,
            VolumeRecordKind::CreateEnd,
            last,
        ]
        .into_iter()
        .enumerate()
        {
            std::fs::write(
                records.join(format!("{sequence:020}")),
                VolumeRecord::new(kind, volume_id).encode(),
            )
            .expect("record");
        }
    }

    let _volumes = with_repairs(&directory, Box::new(CleanRepair));

    for destroyed in [volume(2), volume(3)] {
        assert!(!record_directory(&directory, destroyed).exists());
        assert!(!key_directory(&directory, destroyed).exists());
    }
    assert!(
        key_directory(&directory, volume(4)).join("dek").exists(),
        "a volume nobody destroyed keeps its key"
    );
}

/// The volume directory is already gone when the key refuses, so the retry must not trip on it.
#[test]
fn a_destroy_whose_key_step_failed_succeeds_on_retry() {
    let directory = tempfile::tempdir().expect("temp dir");
    let volumes = with_repairs(&directory, Box::new(CleanRepair));
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    let sealed = key_directory(&directory, volume(1)).join("dek");
    std::fs::remove_file(&sealed).expect("key");
    std::fs::create_dir(&sealed).expect("a directory no key unlink removes");

    assert!(matches!(
        volumes.destroy(volume(1), instance(9)),
        Err(VolumeError::Encryption(_))
    ));
    assert_eq!(
        volumes.attach(&attach(1, 9, 2, 10)),
        Err(VolumeError::Busy("a delete is in progress"))
    );
    std::fs::remove_dir(&sealed).expect("obstacle");
    volumes
        .destroy(volume(1), instance(9))
        .expect("the retry finishes");
    volumes
        .attach(&attach(2, 9, 3, 10))
        .expect("the Instance is free to own another volume");
}
