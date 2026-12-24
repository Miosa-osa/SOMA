//! Which of the disks earlier restores replaced the store removes, and which it never does.

use super::{
    unanswered::{Host, ORIGINAL, REPLACED, fail_to_stage, operation},
    *,
};
use crate::{
    InstanceId,
    volume::{CheckpointVolumeRequest, CleanRepair},
};

/// Stages and publishes the restore `host` names over the volume as it is, and stops its machine.
fn restore(host: &Host, store: &DirectoryVolumes) {
    let path = host.restore();
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let replacement = private(&path.join(VOLUME_FILE), REPLACED);
    let original = open_regular(&store.file(host.request.volume), true).unwrap();
    let intent = Intent {
        fingerprint: store.restore_fingerprint(&host.request).unwrap(),
        original: inode(&original).unwrap(),
        replacement: inode(&replacement).unwrap(),
        transition: store
            .inspect(host.request.volume)
            .unwrap()
            .last_transition_nanos,
    };
    private(&path.join(INTENT), &intent.encode());
    drop(original);
    lock(&replacement).unwrap();
    store.activate_workspace_restore(&host.request).unwrap();
}

fn answer(host: &Host, store: &DirectoryVolumes) {
    store
        .note_restore_answered(host.request.checkpoint.source, host.request.operation)
        .unwrap();
}

/// Every completed restore kept the disk it replaced until the volume was destroyed.
#[test]
fn staging_a_restore_removes_the_disks_only_answered_ones_replaced() {
    let mut host = Host::new();
    drop(private(
        &host.directory().join(VOLUME_FILE),
        b"before any restore",
    ));
    let mut restores = Vec::new();
    // The second one's answer never reaches the store, and a plain start follows the first.
    for (byte, answered) in [(11, true), (12, false), (13, true), (14, true)] {
        host.request.operation = operation(byte);
        let store = host.open();
        fail_to_stage(&store, &host.request);
        for (path, answered) in &restores {
            let kept: &PathBuf = path;
            assert_eq!(kept.exists(), !answered);
        }
        restore(&host, &store);
        if answered {
            answer(&host, &store);
        }
        host.detach(&store, byte + 20);
        if byte == 11 {
            store.binding(host.request.checkpoint.source).unwrap();
            host.detach(&store, 41);
        }
        assert!(host.restore().join(RETAINED).is_file());
        restores.push((host.restore(), answered));
    }
}

/// An attach moves the volume to another Instance, and the restore of the first one was then
/// reported as settled and its previous disk removed by the next restore of the second.
#[test]
fn a_volume_taken_over_after_an_unanswered_restore_keeps_the_disk_it_replaced() {
    for asked in [true, false] {
        let host = Host::new();
        let first = host.request;
        drop(private(&host.directory().join(VOLUME_FILE), ORIGINAL));
        let store = host.open();
        restore(&host, &store);
        host.detach(&store, 21);

        let mut taker = host;
        let second = InstanceId::new([7; 16]).unwrap();
        taker.request.operation = operation(9);
        taker.request.checkpoint = CheckpointVolumeRequest {
            source: second,
            destination: second,
            ..first.checkpoint
        };
        store.attach(&taker.attach(31)).unwrap();
        taker.detach(&store, 22);
        if asked {
            assert_eq!(
                store.settle_workspace_restore(first.checkpoint.source, first.operation),
                Err(VolumeError::ChangedIntent)
            );
            assert!(store.reconcile_workspace_restore(&first).is_err());
        }
        // The first Instance no longer owns the volume, so it cannot answer for it either.
        let answered = store.note_restore_answered(first.checkpoint.source, first.operation);
        assert!(matches!(answered, Err(VolumeError::Missing(_))));

        fail_to_stage(&store, &taker.request);
        let previous = restore_path(&taker.directory(), first.operation).join(RETAINED);
        assert_eq!(fs::read(previous).unwrap(), ORIGINAL);
        assert_eq!(taker.disk(), REPLACED);
    }
}

/// The disk holds what its owner wrote since the answer, at a revision the restore itself wrote.
#[test]
fn an_answered_restore_is_never_reverted() {
    let host = Host::new();
    let store = host.open();
    let worker = host.staged();
    let answered =
        || store.note_restore_answered(host.request.checkpoint.source, host.request.operation);
    assert_eq!(answered(), Err(VolumeError::ChangedIntent), "only staged");
    lock(&worker).unwrap();
    store.activate_workspace_restore(&host.request).unwrap();
    answered().unwrap();
    answered().unwrap();
    drop(worker);
    host.detach(&store, 21);

    store.reconcile_workspace_restore(&host.request).unwrap();
    store
        .settle_workspace_restore(host.request.checkpoint.source, host.request.operation)
        .unwrap();
    assert_eq!(host.disk(), REPLACED);
    assert!(host.restore().join(RETAINED).is_file());
}

/// Such a host answered every settle with a refusal, so a start that staged nothing was
/// unsettled for good. A host whose data mount is gone still refuses.
#[test]
fn a_store_without_its_mount_settles_only_while_its_records_name_no_volume() {
    let root = tempfile::tempdir().unwrap();
    let records = root.path().join("records");
    let store = DirectoryVolumes::open_uncertified(
        &root.path().join("volumes"),
        &records,
        Box::new(CleanRepair),
        false,
    )
    .unwrap();
    let settle = || store.settle_workspace_restore(InstanceId::new([1; 16]).unwrap(), operation(4));
    settle().unwrap();

    let volume = VolumeId::new([2; 16]).unwrap();
    store
        .transition(crate::VolumeRecordKind::CreateBegin, volume)
        .unwrap();
    assert!(matches!(settle(), Err(VolumeError::Encryption(_))));
}
