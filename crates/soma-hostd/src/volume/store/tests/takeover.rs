//! A volume moves to a new Instance only once the machine that owned it is gone (SOMA#231).

use super::*;

/// SOMA#231: the machine that owned the volume is gone (it crashed, or it was detached), so an
/// attach for another Instance of the same tenant takes the volume over. Only Linux has the
/// process table the proof reads; elsewhere a takeover is refused.
#[cfg(target_os = "linux")]
#[test]
fn a_volume_whose_machine_is_gone_is_taken_over_by_a_new_instance() {
    for detached_first in [true, false] {
        let (_work, volumes) = store();
        volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
        fs::File::create(volumes.file(volume(1))).expect("volume file");
        if detached_first {
            volumes.detach(&detach(1, 9, 2)).expect("detaches");
        }
        let outcome = volumes
            .attach(&attach(1, 8, 3, 10))
            .expect("a volume nobody holds moves to the new Instance");
        assert_eq!(outcome.state, VolumeState::Attached);
        assert_eq!(
            volumes.inspect(volume(1)).expect("exists").instance,
            Some(instance(8))
        );
        assert_eq!(volumes.owned(instance(8)).expect("owned").volume, volume(1));
        assert!(
            volumes.owned(instance(9)).is_err(),
            "the old Instance owns nothing"
        );
    }
}

#[test]
fn a_volume_whose_worker_still_holds_its_lock_is_never_taken_over() {
    let (_work, volumes) = store();
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    let worker = fs::File::create(volumes.file(volume(1))).expect("volume file");
    worker.try_lock().expect("the live worker's lock");
    assert_eq!(
        volumes.attach(&attach(1, 8, 2, 10)),
        Err(VolumeError::Busy("the volume is still in use"))
    );
    assert_eq!(
        volumes.inspect(volume(1)).expect("exists").instance,
        Some(instance(9))
    );
}

#[test]
fn an_attach_by_the_owner_of_a_volume_its_machine_holds_is_busy_and_repairs_nothing() {
    let (_work, volumes) = store();
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    let worker = fs::File::create(volumes.file(volume(1))).expect("volume file");
    worker.try_lock().expect("the live worker's lock");
    assert_eq!(
        volumes.attach(&attach(1, 9, 2, 10)),
        Err(VolumeError::Busy("the volume is still in use"))
    );
    drop(worker);
    volumes
        .attach(&attach(1, 9, 3, 10))
        .expect("once the machine is gone the owner attaches again");
}

#[test]
fn a_volume_of_another_tenant_is_never_taken_over() {
    let (_work, volumes) = store();
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    fs::File::create(volumes.file(volume(1))).expect("volume file");
    let recorded = volumes.inspect(volume(1)).expect("exists");
    // Naming the Instance the volume is recorded under proves nothing about the tenant.
    for (named, operation) in [(8, 2), (9, 3)] {
        let mut other = attach(1, named, operation, 10);
        other.tenant = "tenant-beta".to_owned();
        assert_eq!(
            volumes.attach(&other),
            Err(VolumeError::Busy("the volume belongs to another Instance"))
        );
        assert_eq!(volumes.inspect(volume(1)).expect("exists"), recorded);
    }
}

/// SOMA#234: a start of a volume a live machine holds is refused as busy, not repaired.
#[test]
fn a_start_of_a_volume_a_live_machine_holds_is_refused_as_busy() {
    let (_work, volumes) = store();
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    let worker = fs::File::create(volumes.file(volume(1))).expect("volume file");
    worker
        .try_lock()
        .expect("the first create's machine holds the volume");
    assert_eq!(
        volumes.binding(instance(9)).map(|binding| binding.volume),
        Err(VolumeError::Busy("the volume is still in use"))
    );
    drop(worker);
    volumes
        .binding(instance(9))
        .expect("once the machine is gone the start proceeds");
}

/// SOMA#268: a destroy erases the data, so it is refused unless it names the bound Instance.
#[test]
fn a_destroy_naming_another_instance_is_refused_and_changes_nothing() {
    let (work, volumes) = store();
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    fs::File::create(volumes.file(volume(1))).expect("volume file");
    let records = record_count(work.path(), volume(1));
    for bound in [VolumeState::Attached, VolumeState::Detached] {
        assert_eq!(
            volumes.destroy(volume(1), instance(8)),
            Err(VolumeError::InstanceMismatch(
                "the volume is bound to another Instance"
            ))
        );
        assert!(volumes.file(volume(1)).exists(), "the data is still there");
        assert_eq!(volumes.inspect(volume(1)).expect("exists").state, bound);
        if bound == VolumeState::Attached {
            volumes.detach(&detach(1, 9, 2)).expect("detaches");
        }
    }
    assert_eq!(record_count(work.path(), volume(1)), records + 2);
    volumes
        .destroy(volume(1), instance(9))
        .expect("the bound Instance destroys it");
    assert!(!volumes.directory(volume(1)).exists());
    // Nothing is left to protect, so a replay succeeds whoever it names.
    volumes.destroy(volume(1), instance(8)).expect("replays");
}

/// A volume is never resized, so a new Instance is not told it got a larger one.
#[cfg(target_os = "linux")]
#[test]
fn a_takeover_that_asks_for_a_larger_class_is_refused_and_moves_nothing() {
    let (_work, volumes) = store();
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    fs::File::create(volumes.file(volume(1))).expect("volume file");
    volumes.detach(&detach(1, 9, 2)).expect("detaches");
    let recorded = volumes.inspect(volume(1)).expect("exists");
    assert_eq!(
        volumes.attach(&attach(1, 8, 3, 20)),
        Err(VolumeError::Geometry(
            "the requested class is above the volume's own"
        ))
    );
    assert_eq!(volumes.inspect(volume(1)).expect("exists"), recorded);
}

/// After a host reboot the control plane attaches a stopped sandbox's volume again before it
/// starts it, with the largest class its records name, which can be above the volume's own.
#[test]
fn the_owner_claims_its_volume_back_with_a_larger_class_and_can_start() {
    let (work, volumes) = store();
    volumes.attach(&attach(1, 9, 1, 10)).expect("attaches");
    fs::File::create(volumes.file(volume(1))).expect("volume file");
    volumes.detach(&detach(1, 9, 2)).expect("detaches");
    drop(volumes);
    let volumes = with_repairs(&work, Box::new(CleanRepair));
    volumes
        .attach(&attach(1, 9, 3, 20))
        .expect("the owner attaches again");
    let binding = volumes.binding(instance(9)).expect("starts");
    assert_eq!(binding.volume, volume(1));
    assert_eq!(binding.size_class_gib, 10, "the volume keeps its size");
}
