//! What a store does with a volume directory a stop left unfinished, or whose sidecar is damaged.

use super::*;
use crate::volume::record::{VolumeRecord, VolumeRecordKind};

fn recording(directory: &tempfile::TempDir) -> (DirectoryVolumes, Arc<Mutex<Vec<&'static str>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let volumes = with_repairs(
        directory,
        Box::new(Recording {
            calls: Arc::clone(&calls),
        }),
    );
    (volumes, calls)
}

fn key_of(directory: &tempfile::TempDir) -> Vec<u8> {
    let keys = directory.path().join("records/keys");
    fs::read(keys.join(volume(1).hex()).join("dek")).expect("key")
}

/// The tenant whose data it is keeps it, and nobody else is let in, before and after a restart.
#[test]
fn a_volume_whose_sidecar_cannot_be_read_is_kept_and_served_to_nobody() {
    let directory = tempfile::tempdir().expect("temp dir");
    let volumes = with_repairs(&directory, Box::new(CleanRepair));
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    volumes.attach(&attach(2, 7, 2, 10)).expect("attaches");
    fs::write(volumes.file(volume(1)), b"data").expect("data");
    let sidecar = volumes.directory(volume(1)).join(SIDECAR_FILE);
    let whole = fs::read(&sidecar).expect("sidecar");
    let foreign = fs::read(volumes.directory(volume(2)).join(SIDECAR_FILE)).expect("sidecar");
    let key = key_of(&directory);
    let records = record_count(directory.path(), volume(1));
    drop(volumes);

    let mut other = attach(1, 8, 3, 10);
    other.tenant = "tenant-beta".to_owned();
    for damaged in [&b"cut"[..], &foreign] {
        fs::write(&sidecar, damaged).expect("damage");
        for _restart in 0..2 {
            let (volumes, calls) = recording(&directory);
            for request in [&other, &attach(1, 9, 4, 10)] {
                assert_eq!(
                    volumes.attach(request),
                    Err(VolumeError::Busy("the volume path already holds data"))
                );
            }
            assert!(
                volumes.destroy(volume(1), instance(8)).is_err(),
                "data that is still there was not destroyed"
            );
            assert!(calls.lock().expect("lock").is_empty());
            assert_eq!(fs::read(&sidecar).expect("sidecar"), damaged);
            assert_eq!(fs::read(volumes.file(volume(1))).expect("data"), b"data");
            assert_eq!(key_of(&directory), key, "its key was replaced");
            assert_eq!(record_count(directory.path(), volume(1)), records);
        }
    }

    fs::write(&sidecar, whole).expect("an operator restores it");
    let (volumes, _calls) = recording(&directory);
    assert_eq!(
        volumes.inspect(volume(1)).expect("exists").tenant,
        "tenant-alpha"
    );
}

/// A host that stopped inside a create leaves nothing the next attach trips on, and one that
/// stopped after it, or an older volume, loses nothing.
#[test]
fn opening_takes_back_a_create_that_did_not_end() {
    for (ended, expected) in [(false, vec!["create", "repair"]), (true, vec!["repair"])] {
        let directory = tempfile::tempdir().expect("temp dir");
        let volumes = with_repairs(&directory, Box::new(CleanRepair));
        volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
        fs::write(volumes.file(volume(1)), b"").expect("a file with no filesystem");
        drop(volumes);
        let records = directory.path().join("records").join(volume(1).hex());
        fs::remove_dir_all(&records).expect("records");
        fs::create_dir(&records).expect("records");
        let kinds: &[_] = if ended {
            // The create ended, and a create under an older build began over it.
            &[
                VolumeRecordKind::CreateBegin,
                VolumeRecordKind::CreateEnd,
                VolumeRecordKind::CreateBegin,
            ]
        } else {
            &[VolumeRecordKind::CreateBegin]
        };
        for (sequence, kind) in kinds.iter().enumerate() {
            fs::write(
                records.join(format!("{sequence:020}")),
                VolumeRecord::new(*kind, volume(1)).encode(),
            )
            .expect("record");
        }

        let (volumes, calls) = recording(&directory);
        assert_eq!(volumes.file(volume(1)).exists(), ended);
        volumes
            .attach(&attach(1, if ended { 9 } else { 8 }, 2, 10))
            .expect("the attach goes through");
        assert_eq!(*calls.lock().expect("lock"), expected);
    }
}

/// A crash while the first record was written leaves a torn one. The create asked again is
/// interrupted too, and the volume id is still not lost.
#[test]
fn a_second_interrupted_create_after_a_torn_record_is_taken_back_as_well() {
    let directory = tempfile::tempdir().expect("temp dir");
    let records = directory.path().join("records").join(volume(1).hex());
    fs::create_dir_all(&records).expect("records");
    let begun = VolumeRecord::new(VolumeRecordKind::CreateBegin, volume(1)).encode();
    fs::write(records.join(format!("{:020}", 0)), &begun[..20]).expect("a torn record");

    let volumes = with_repairs(&directory, Box::new(CleanRepair));
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    fs::write(volumes.file(volume(1)), b"").expect("a file with no filesystem");
    drop(volumes);
    // The second stop came before the create ended, so what followed its first record is not there.
    let mut written: Vec<_> = fs::read_dir(&records)
        .expect("records")
        .map(|entry| entry.expect("record").path())
        .collect();
    written.sort();
    for later in &written[written.len() - 3..] {
        fs::remove_file(later).expect("a later record");
    }

    let (volumes, calls) = recording(&directory);
    assert!(!volumes.directory(volume(1)).exists());
    volumes
        .attach(&attach(1, 8, 2, 10))
        .expect("the volume id can be used again");
    assert_eq!(*calls.lock().expect("lock"), ["create", "repair"]);
}

/// A copied volume is published whole, so one whose origin cannot be looked up is not removed.
#[cfg(unix)]
#[test]
fn opening_keeps_an_unfinished_volume_whose_origin_cannot_be_looked_up() {
    let directory = tempfile::tempdir().expect("temp dir");
    let volumes = with_repairs(&directory, Box::new(CleanRepair));
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    let origin = volumes
        .directory(volume(1))
        .join(super::super::scan::ORIGIN);
    std::os::unix::fs::symlink(&origin, &origin).expect("a link no lookup can follow");
    drop(volumes);
    let records = directory.path().join("records").join(volume(1).hex());
    for sequence in 1..4 {
        fs::remove_file(records.join(format!("{sequence:020}"))).expect("a later record");
    }

    let volumes = with_repairs(&directory, Box::new(CleanRepair));
    assert!(volumes.inspect(volume(1)).is_ok(), "the copy was removed");
}
