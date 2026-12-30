use std::{
    io::{Read as _, Seek as _, Write as _},
    os::unix::fs::OpenOptionsExt as _,
};

use super::*;
use crate::{
    AttachRequest, GenerationId, InstanceId, OperationId, VolumeId, VolumeStore,
    volume::{CleanRepair, keyring::HostKeyring},
};

/// What a write of the end record that failed after the volume was published leaves.
fn tear_end_record(records: &std::path::Path) {
    let end = records.join(format!("{:020}", 1));
    let record = crate::VolumeRecord::decode(&fs::read(&end).unwrap()).unwrap();
    assert_eq!(record.kind, crate::VolumeRecordKind::CreateEnd);
    fs::write(&end, b"").unwrap();
}

/// Opens the archive as the copy starts, when a caller told that there is no volume forgets it.
fn open_while_coming(
    store: &DirectoryVolumes,
    request: &WorkspaceImportRequest,
    archive: &std::path::Path,
) -> Result<File, VolumeError> {
    let (volume, instance) = (request.destination.volume, request.destination.instance);
    let busy = Err(VolumeError::Busy(
        "a checkpoint is being copied to the volume",
    ));
    assert_eq!(store.inspect(volume).map(|_| ()), busy);
    assert_eq!(store.owned(instance).map(|_| ()), busy);
    assert_eq!(store.destroy(volume, instance), busy);
    File::open(archive).map_err(|_| IO_FAILURE)
}

#[test]
fn verified_cold_import_is_detached_durable_and_cannot_overwrite_later_data() {
    let root = tempfile::tempdir().unwrap();
    let record_root = root.path().join("records");
    let volumes = root.path().join("volumes");
    let open = || {
        DirectoryVolumes::open_with_keys(
            &volumes,
            &record_root,
            Box::new(CleanRepair),
            true,
            Box::new(HostKeyring::at(root.path().join("master"), &record_root)),
        )
        .unwrap()
    };
    let store = open();
    let archive = root.path().join("archive");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&archive)
        .unwrap();
    file.write_all(b"restored marker").unwrap();
    file.set_len(1 << 30).unwrap();
    drop(file);
    let digest = {
        let mut hash = Sha256::new();
        let mut chunk = vec![0_u8; 1 << 20];
        let mut archive = File::open(&archive).unwrap();
        for _ in 0..1024 {
            archive.read_exact(&mut chunk).unwrap();
            hash.update(&chunk);
        }
        RequestFingerprint::new(hash.finalize().into()).unwrap()
    };

    let target = VolumeId::new([3; 16]).unwrap();
    let request = WorkspaceImportRequest {
        source: InstanceId::new([1; 16]).unwrap(),
        checkpoint: OperationId::new([2; 16]).unwrap(),
        digest,
        destination: AttachRequest {
            operation: OperationId::new([5; 16]).unwrap(),
            instance: InstanceId::new([1; 16]).unwrap(),
            volume: target,
            fingerprint: RequestFingerprint::new([6; 32]).unwrap(),
            size_class_gib: 1,
            generation: GenerationId::new([7; 32]).unwrap(),
            tenant: "tenant-alpha".to_owned(),
        },
    };
    let full = open().with_reserve(u64::MAX);
    assert!(matches!(
        full.install_verified_workspace(&request, || File::open(&archive).map_err(|_| IO_FAILURE)),
        Err(VolumeError::Capacity(_))
    ));
    assert_eq!(fs::read_dir(&volumes).unwrap().count(), 0);

    let binding = store
        .install_verified_workspace(&request, || open_while_coming(&store, &request, &archive))
        .unwrap();
    let sidecar = store.inspect(target).unwrap();
    assert_eq!(sidecar.state, VolumeState::Detached);
    assert_eq!(sidecar.generation, Some(request.destination.generation));
    assert_eq!(sidecar.tenant, request.destination.tenant);
    let mut volume = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&binding.path)
        .unwrap();
    let mut marker = [0; 15];
    volume.read_exact(&mut marker).unwrap();
    assert_eq!(&marker, b"restored marker");
    volume.rewind().unwrap();
    volume.write_all(b"updated marker!").unwrap();
    drop(store);
    tear_end_record(&record_root.join(target.hex()));

    let restarted = open();
    restarted
        .install_verified_workspace(&request, || panic!("exact replay must not copy again"))
        .unwrap();
    volume.rewind().unwrap();
    volume.read_exact(&mut marker).unwrap();
    assert_eq!(&marker, b"updated marker!");
    let mut wrong = request.clone();
    wrong.destination.tenant = "tenant-beta".to_owned();
    assert!(matches!(
        restarted.install_verified_workspace(&wrong, || panic!(
            "changed ownership must be refused before copying"
        )),
        Err(VolumeError::ChangedIntent)
    ));
    let mut second = request.clone();
    second.destination.operation = OperationId::new([8; 16]).unwrap();
    second.destination.volume = VolumeId::new([4; 16]).unwrap();
    assert!(matches!(
        restarted.install_verified_workspace(&second, || panic!(
            "an Instance that owns a volume must be refused before copying"
        )),
        Err(VolumeError::Busy(
            "the destination already owns a workspace"
        ))
    ));
}

#[test]
fn an_import_never_starts_over_a_destroy_that_still_owes_its_key() {
    let root = tempfile::tempdir().unwrap();
    let record_root = root.path().join("records");
    let target = VolumeId::new([2; 16]).unwrap();
    let records = record_root.join(target.hex());
    fs::create_dir_all(&records).unwrap();
    fs::write(
        records.join(format!("{:020}", 0)),
        crate::VolumeRecord::new(crate::VolumeRecordKind::DestroyBegin, target).encode(),
    )
    .unwrap();
    // A directory where the sealed key belongs is a key no unlink removes.
    let key = record_root.join("keys").join(target.hex()).join("dek");
    fs::create_dir_all(&key).unwrap();
    let archive = root.path().join("archive");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&archive)
        .unwrap();
    let block = vec![0_u8; 1 << 20];
    let mut hash = Sha256::new();
    for _ in 0..1024 {
        hash.update(&block);
    }
    file.write_all(&block).unwrap();
    file.set_len(1 << 30).unwrap();
    let request = WorkspaceImportRequest {
        source: InstanceId::new([1; 16]).unwrap(),
        checkpoint: OperationId::new([7; 16]).unwrap(),
        digest: RequestFingerprint::new(hash.finalize().into()).unwrap(),
        destination: AttachRequest {
            operation: OperationId::new([8; 16]).unwrap(),
            fingerprint: RequestFingerprint::new([9; 32]).unwrap(),
            instance: InstanceId::new([3; 16]).unwrap(),
            volume: target,
            size_class_gib: 1,
            generation: GenerationId::new([4; 32]).unwrap(),
            tenant: "tenant-alpha".to_owned(),
        },
    };
    let store = DirectoryVolumes::open_with_keys(
        &root.path().join("volumes"),
        &record_root,
        Box::new(CleanRepair),
        true,
        Box::new(HostKeyring::at(root.path().join("master"), &record_root)),
    )
    .unwrap();
    assert!(matches!(
        store.install_verified_workspace(&request, || File::open(&archive).map_err(|_| IO_FAILURE)),
        Err(VolumeError::Busy("a delete is in progress"))
    ));
    assert!(
        store.destroy_interrupted(target).unwrap(),
        "the destroy is still owed"
    );
}
