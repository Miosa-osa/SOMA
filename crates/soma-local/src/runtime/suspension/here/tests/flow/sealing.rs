//! A seal that fails for a moment, once the machine whose state it seals is gone.

use std::{fs, io::Write as _, thread, time::Duration};

use soma::{LaunchMachineRequest, MachineShape};

use super::{
    MemoryStateStore, Suspensions, happy, image, instance, launch, operation, resume, resuming,
    suspend, suspend_request, suspension_id,
};
use crate::suspension::{engine_request, note_lost_writes, note_vcpus};

/// One failure of the store threw the staged members away, and the sandbox with them. The last
/// attempt then began three seconds after the first, two before the time was up.
#[test]
fn a_seal_the_store_refuses_for_four_seconds_does_not_cost_the_sandbox() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let mut engine = happy(&MemoryStateStore::new());
    launch(&mut engine, 'a');
    // A file stands where the sidecars' directory belongs until the seal has failed on it.
    let request = suspend_request('a', 'b');
    let kept = root.path().join("suspensions/kept");
    fs::create_dir_all(root.path().join("suspensions")).expect("store");
    fs::write(&kept, b"").expect("in the way");
    let clearing = thread::spawn(move || {
        thread::sleep(Duration::from_secs(4));
        fs::remove_file(kept).expect("cleared");
    });

    let sealed = suspend(&mut engine, &suspensions, &request).expect("sealed after all");
    clearing.join().expect("cleared");
    resume(&mut engine, &suspensions, &resuming(&sealed, 'c')).expect("resumed");
}

/// The Suspension has its name and only the sync of its key's failed. Sealing it again would be
/// refused as already there, so the next attempt syncs the names and answers what was sealed.
///
/// The keys are taken away while the first member is read, which a named pipe holds up.
#[test]
fn a_seal_whose_names_were_not_synced_is_settled_by_its_next_attempt() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let mut engine = happy(&MemoryStateStore::new());
    launch(&mut engine, 'a');
    let request = suspend_request('a', 'b');
    let id = suspension_id(&request);
    let staging = suspensions.stage(id).expect("staged");
    let profile = suspensions.ready().expect("ready");
    let suspended = engine
        .suspend_machine(&engine_request(&request, staging.path()))
        .expect("read");
    let memory = staging.path().join("memory.raw");
    fs::remove_file(&memory).expect("removed");
    let made = std::process::Command::new("mkfifo").arg(&memory).status();
    assert!(made.expect("mkfifo").success());
    let store = root.path().join("suspensions");
    let (keys, away) = (store.join("records/keys"), store.join("away"));

    let sealed = thread::scope(|scope| {
        let sealing = scope.spawn(|| {
            // The keys are back only once an attempt has failed without them.
            let between = |_| {
                assert!(
                    store.join(id.hex()).exists(),
                    "the member files were sealed"
                );
                fs::rename(&away, &keys).expect("back, after one failure");
            };
            let machine = (suspended.receipt(), profile);
            suspensions.seal_waiting(id, &staging, &request, machine, between)
        });
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .open(&memory)
            .expect("the seal reads it");
        fs::rename(&keys, &away).expect("moved");
        writer.write_all(b"member").expect("written");
        drop(writer);
        sealing.join().expect("joined")
    })
    .expect("sealed after all");
    drop(staging);
    assert_eq!(sealed.sealed_bytes, 18);
    resume(&mut engine, &suspensions, &resuming(&sealed, 'c')).expect("resumed");
}

/// A resume gave the machine back the CPU of its launch, whatever it had been resized to since.
#[test]
fn a_resume_has_the_cpu_the_machine_was_resized_to() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let mut engine = happy(&MemoryStateStore::new());
    for (suspended, resumed, resized, expected) in [('a', 'c', Some(1), 1), ('d', 'e', None, 4)] {
        let shape = MachineShape::new(4, 16, 16).expect("shape");
        engine
            .launch_machine(LaunchMachineRequest::new(
                operation(suspended),
                instance(suspended),
                image(),
                shape,
            ))
            .expect("launch");
        let request = suspend_request(suspended, 'b');
        let id = suspension_id(&request);
        let staging = suspensions.stage(id).expect("staged");
        let profile = suspensions.ready().expect("ready");
        // The machine's process notes it; one of an earlier build does not.
        if let Some(vcpus) = resized {
            note_vcpus(staging.path(), vcpus).expect("noted");
        }
        let ended = engine
            .suspend_machine(&engine_request(&request, staging.path()))
            .expect("read");
        let sealed = suspensions
            .seal(id, &staging, &request, (ended.receipt(), profile))
            .expect("sealed");
        let launched =
            resume(&mut engine, &suspensions, &resuming(&sealed, resumed)).expect("resumed");
        let shape = launched.receipt().requested_shape();
        assert_eq!((shape.vcpu_count(), shape.memory_mib()), (expected, 16));
    }
}

/// The disk refused the last writes of a machine, and only the host's log said so.
#[test]
fn a_suspension_says_that_the_sandbox_lost_writes_also_when_it_is_answered_again() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let mut engine = happy(&MemoryStateStore::new());
    for (digit, refused) in [('a', 3), ('c', 0)] {
        launch(&mut engine, digit);
        let request = suspend_request(digit, 'b');
        let id = suspension_id(&request);
        let staging = suspensions.stage(id).expect("staged");
        let profile = suspensions.ready().expect("ready");
        let ended = engine
            .suspend_machine(&engine_request(&request, staging.path()))
            .expect("read");
        note_lost_writes(staging.path(), refused).expect("noted");
        let sealed = suspensions
            .seal(id, &staging, &request, (ended.receipt(), profile))
            .expect("sealed");
        drop(staging);
        assert_eq!(sealed.writes_lost, refused > 0);
        let again = suspend(&mut engine, &suspensions, &request).expect("answered again");
        assert_eq!(again.writes_lost, refused > 0);
        // What it is kept with is read back by the resume too.
        let next = if digit == 'a' { 'd' } else { 'e' };
        resume(&mut engine, &suspensions, &resuming(&sealed, next)).expect("resumed");
    }
}
