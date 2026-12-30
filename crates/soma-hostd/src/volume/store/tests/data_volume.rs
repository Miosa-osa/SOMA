//! Store tests for portable extra data volumes (`VolumeKind::Data`, slots `0..4`).

use super::*;
use crate::volume::sidecar::SIDECAR_VERSION;
use crate::{
    DATA_VOLUME_DEVICES, DataVolumeDestroyRequest, DataVolumeSlotRequest, DataVolumeStageRequest,
    VolumeKind,
};

#[allow(clippy::too_many_arguments)]
fn stage_req(
    vol: u8,
    inst: u8,
    op: u8,
    slot: u8,
    read_only: bool,
    size_bytes: u64,
    tenant: &str,
) -> DataVolumeStageRequest {
    DataVolumeStageRequest {
        operation: operation(op),
        instance: instance(inst),
        volume: volume(vol),
        fingerprint: fingerprint(op),
        slot,
        read_only,
        size_bytes,
        tenant: tenant.to_owned(),
    }
}

fn slot_req(vol: u8, inst: u8, op: u8, slot: u8, tenant: &str) -> DataVolumeSlotRequest {
    DataVolumeSlotRequest {
        operation: operation(op),
        instance: instance(inst),
        volume: volume(vol),
        fingerprint: fingerprint(op),
        slot,
        tenant: tenant.to_owned(),
    }
}

fn destroy_req(vol: u8, op: u8, tenant: &str) -> DataVolumeDestroyRequest {
    DataVolumeDestroyRequest {
        operation: operation(op),
        volume: volume(vol),
        fingerprint: fingerprint(op),
        tenant: tenant.to_owned(),
    }
}

fn lock_backing(path: &Path) -> fs::File {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .expect("backing file");
    file.try_lock().expect("exclusive lock");
    file
}

#[test]
fn data_volume_lifecycle_and_cross_instance_portability() {
    let (work, volumes) = store();
    let size = 16 << 20;

    // 1. Stage on instance A, slot 0 (creates sparse volume + v2 sidecar in Staging).
    let stage_a = stage_req(1, 10, 1, 0, false, size, "tenant-alpha");
    let binding = volumes.stage_data_volume(&stage_a).expect("stages");
    assert_eq!(binding.slot, 0);
    assert_eq!(binding.size_bytes, size);
    assert_eq!(
        volumes.inspect(volume(1)).unwrap().state,
        VolumeState::Staging
    );

    // Commit requires the worker lock on volume.img.
    fs::File::create(&binding.path).expect("fixture backing file");
    let commit_a = slot_req(1, 10, 2, 0, "tenant-alpha");
    assert!(matches!(
        volumes.commit_data_volume(&commit_a),
        Err(VolumeError::Busy(_))
    ));
    let worker_a = lock_backing(&binding.path);
    let attached = volumes.commit_data_volume(&commit_a).expect("commits");
    assert_eq!(attached.state, VolumeState::Attached);
    assert_eq!(attached.device, DATA_VOLUME_DEVICES[0]);
    assert_eq!(
        volumes
            .list_data_volumes_for_instance(instance(10))
            .unwrap()
            .len(),
        1
    );

    // Cannot attach to another instance while attached.
    let conflict = stage_req(1, 20, 3, 1, false, size, "tenant-alpha");
    assert!(matches!(
        volumes.stage_data_volume(&conflict),
        Err(VolumeError::AlreadyAttached(_))
    ));

    // Cannot destroy while attached.
    assert!(matches!(
        volumes.destroy_data_volume(&destroy_req(1, 4, "tenant-alpha")),
        Err(VolumeError::AlreadyAttached(_))
    ));

    // Detach waits for worker lock release, then transitions cleanly to Detached.
    let detach_a = slot_req(1, 10, 5, 0, "tenant-alpha");
    assert!(matches!(
        volumes.detach_data_volume(&detach_a),
        Err(VolumeError::Busy(_))
    ));
    drop(worker_a);
    let detached = volumes.detach_data_volume(&detach_a).expect("detaches");
    assert_eq!(detached.state, VolumeState::Detached);
    assert!(
        volumes
            .list_data_volumes_for_instance(instance(10))
            .unwrap()
            .is_empty()
    );

    // 2. Reopen store and attach the SAME data volume to instance B (different instance/generation!),
    //    different slot 2, read-only, size_bytes=0 preserves provisioned size.
    drop(volumes);
    let reopened = with_repairs(&work, Box::new(CleanRepair));
    let stage_b = stage_req(1, 20, 6, 2, true, 0, "tenant-alpha");
    let binding_b = reopened
        .stage_data_volume(&stage_b)
        .expect("portable reattach");
    assert_eq!(binding_b.slot, 2);
    assert!(binding_b.read_only);
    assert_eq!(binding_b.size_bytes, size);
    let worker_b = lock_backing(&binding_b.path);
    let attached_b = reopened
        .commit_data_volume(&slot_req(1, 20, 7, 2, "tenant-alpha"))
        .expect("commits on B");
    assert_eq!(attached_b.device, DATA_VOLUME_DEVICES[2]);
    drop(worker_b);

    // Detach on B and destroy cleanly.
    reopened
        .detach_data_volume(&slot_req(1, 20, 8, 2, "tenant-alpha"))
        .expect("detach B");
    reopened
        .destroy_data_volume(&destroy_req(1, 9, "tenant-alpha"))
        .expect("destroy detached");
    assert!(reopened.inspect(volume(1)).is_err());
    assert!(!reopened.directory(volume(1)).exists());
}

#[test]
fn abort_rolls_back_staging_without_deleting_existing_data() {
    let (_work, volumes) = store();
    let size = 16 << 20;
    let binding = volumes
        .stage_data_volume(&stage_req(2, 10, 1, 1, false, size, "tenant-alpha"))
        .expect("stages");
    fs::write(&binding.path, b"important-data").expect("write");
    volumes
        .abort_data_volume(&slot_req(2, 10, 2, 1, "tenant-alpha"))
        .expect("aborts");
    let sidecar = volumes.inspect(volume(2)).expect("still exists");
    assert_eq!(sidecar.state, VolumeState::Detached);
    assert_eq!(sidecar.instance, None);
    assert_eq!(sidecar.slot, None);
    assert_eq!(fs::read(&binding.path).unwrap(), b"important-data");
}

#[test]
fn data_volume_enforces_tenant_slot_geometry_and_workspace_isolation() {
    let (_work, volumes) = store();
    let size = 16 << 20;

    // Invalid slot rejected.
    assert!(matches!(
        volumes.stage_data_volume(&stage_req(3, 10, 1, 4, false, size, "tenant-alpha")),
        Err(VolumeError::InvalidSlot(_))
    ));
    // Unaligned / tiny size rejected on create.
    assert!(matches!(
        volumes.stage_data_volume(&stage_req(3, 10, 2, 0, false, 4096, "tenant-alpha")),
        Err(VolumeError::Geometry(_))
    ));

    // Attach workspace volume on slot 6 AND data volume on slot 0 for the SAME instance.
    volumes
        .attach(&attach(5, 10, 3, 10))
        .expect("workspace attach");
    let binding = volumes
        .stage_data_volume(&stage_req(3, 10, 4, 0, false, size, "tenant-alpha"))
        .expect("data stage");
    let worker = lock_backing(&binding.path);
    volumes
        .commit_data_volume(&slot_req(3, 10, 5, 0, "tenant-alpha"))
        .expect("data commit");

    // Workspace owned() only sees workspace (5), and data list only sees data (3).
    assert_eq!(volumes.owned(instance(10)).unwrap().volume, volume(5));
    let listed = volumes
        .list_data_volumes_for_instance(instance(10))
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].volume, volume(3));

    // Cross-kind operations fail cleanly with WrongKind.
    assert!(matches!(
        volumes.stage_data_volume(&stage_req(5, 10, 6, 1, false, size, "tenant-alpha")),
        Err(VolumeError::WrongKind(_))
    ));
    assert!(matches!(
        volumes.attach(&attach(3, 10, 7, 10)),
        Err(VolumeError::WrongKind(_))
    ));
    assert!(matches!(
        volumes.destroy_data_volume(&destroy_req(5, 8, "tenant-alpha")),
        Err(VolumeError::WrongKind(_))
    ));

    // Occupied slot on same instance refuses a second volume.
    assert!(matches!(
        volumes.stage_data_volume(&stage_req(4, 10, 9, 0, false, size, "tenant-alpha")),
        Err(VolumeError::AlreadyAttached(_))
    ));

    // Wrong tenant rejected on stage, detach, destroy.
    drop(worker);
    assert!(matches!(
        volumes.detach_data_volume(&slot_req(3, 10, 10, 0, "tenant-beta")),
        Err(VolumeError::WrongTenant(_))
    ));
    volumes
        .detach_data_volume(&slot_req(3, 10, 11, 0, "tenant-alpha"))
        .expect("owner detaches");
    assert!(matches!(
        volumes.stage_data_volume(&stage_req(3, 20, 12, 0, false, 0, "tenant-beta")),
        Err(VolumeError::WrongTenant(_))
    ));
    assert!(matches!(
        volumes.destroy_data_volume(&destroy_req(3, 13, "tenant-beta")),
        Err(VolumeError::WrongTenant(_))
    ));
}

#[test]
fn sidecar_v1_workspace_decodes_seamlessly_alongside_v2_data_volumes() {
    let (work, volumes) = store();
    volumes.attach(&attach(6, 11, 1, 10)).expect("v1 workspace");
    let raw = fs::read(volumes.directory(volume(6)).join(SIDECAR_FILE)).unwrap();
    assert_eq!(
        u16::from_be_bytes([raw[8], raw[9]]),
        SIDECAR_VERSION,
        "workspace keeps v1 format"
    );

    let binding = volumes
        .stage_data_volume(&stage_req(7, 11, 2, 0, false, 16 << 20, "tenant-alpha"))
        .expect("v2 data");
    let worker = lock_backing(&binding.path);
    volumes
        .commit_data_volume(&slot_req(7, 11, 3, 0, "tenant-alpha"))
        .expect("commit");
    drop(worker);
    drop(volumes);

    let reopened = with_repairs(&work, Box::new(CleanRepair));
    let ws = reopened.inspect(volume(6)).expect("v1 reloads");
    assert_eq!(ws.kind, VolumeKind::Workspace);
    assert_eq!(ws.size_class_gib, 10);
    let dv = reopened.inspect(volume(7)).expect("v2 reloads");
    assert_eq!(dv.kind, VolumeKind::Data);
    assert_eq!(dv.slot, Some(0));
    assert_eq!(dv.size_bytes, 16 << 20);
}
