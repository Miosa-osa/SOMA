use super::*;

#[test]
fn undeclared_extra_volumes_do_nothing_at_boot_and_answer_unsupported() {
    let mut extra = ExtraVolumes::new(0);
    extra.boot().expect("zero extra slots is a no-op");
    for slot in 0..EXTRA_VOLUME_SLOT_COUNT {
        let outcome = extra.perform(ExtraVolumeRequest::mount(slot, false).expect("req"));
        assert_eq!(outcome.slot(), slot);
        assert_eq!(outcome.status(), ExtraVolumeStatus::Unsupported);
    }
}

#[test]
fn out_of_range_declared_slot_reports_invalid_slot() {
    let mut extra = ExtraVolumes::new(2);
    let outcome = extra.perform(ExtraVolumeRequest::mount(2, false).expect("req"));
    assert_eq!(outcome.status(), ExtraVolumeStatus::InvalidSlot);
    let outcome = extra.perform(ExtraVolumeRequest::unmount(3).expect("req"));
    assert_eq!(outcome.status(), ExtraVolumeStatus::InvalidSlot);
}

#[test]
fn offline_slot_refuses_unmount_with_not_mounted() {
    let mut extra = ExtraVolumes::new(1);
    let lease = tempfile::tempfile().expect("temp lease");
    extra.slots[0] = SlotState::Offline(lease);
    let outcome = extra.perform(ExtraVolumeRequest::unmount(0).expect("req"));
    assert_eq!(outcome.status(), ExtraVolumeStatus::NotMounted);
}

#[test]
fn already_mounted_slot_refuses_duplicate_mount() {
    let mut extra = ExtraVolumes::new(2);
    extra.slots[1] = SlotState::Mounted { read_only: false };
    let outcome = extra.perform(ExtraVolumeRequest::mount(1, false).expect("req"));
    assert_eq!(outcome.status(), ExtraVolumeStatus::AlreadyMounted);
    let outcome = extra.perform(ExtraVolumeRequest::mount(1, true).expect("req"));
    assert_eq!(outcome.status(), ExtraVolumeStatus::AlreadyMounted);
}

#[test]
fn inconsistent_slot_reports_inconsistent_on_mount_and_unmount() {
    let mut extra = ExtraVolumes::new(1);
    extra.slots[0] = SlotState::Inconsistent;
    assert_eq!(
        extra
            .perform(ExtraVolumeRequest::mount(0, false).expect("req"))
            .status(),
        ExtraVolumeStatus::Inconsistent
    );
    assert_eq!(
        extra
            .perform(ExtraVolumeRequest::unmount(0).expect("req"))
            .status(),
        ExtraVolumeStatus::Inconsistent
    );
}

#[test]
fn mount_points_and_devices_follow_fixed_slot_contract() {
    assert_eq!(
        EXTRA_VOLUME_DEVICES,
        ["/dev/vdd", "/dev/vde", "/dev/vdf", "/dev/vdg"]
    );
    for slot in 0..EXTRA_VOLUME_SLOT_COUNT {
        assert_eq!(mount_point(slot), format!("/mnt/volumes/{slot}"));
    }
}
