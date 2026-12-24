//! A suspension or a resume whose last step failed after the one that counts had succeeded.

use soma::{InstanceTurn, StateRecord, StateRevision, StateStore, StateStoreFailure, StoredState};

use super::*;

/// The in-memory store, refusing the exchanges `refused` counts to.
struct Refusing {
    store: MemoryStateStore,
    exchanges: usize,
    refused: std::ops::RangeInclusive<usize>,
}

impl StateStore for Refusing {
    fn create(
        &mut self,
        instance: &InstanceId,
        record: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        self.store.create(instance, record)
    }
    fn load(&mut self, instance: &InstanceId) -> Result<Option<StoredState>, StateStoreFailure> {
        self.store.load(instance)
    }
    fn compare_exchange(
        &mut self,
        instance: &InstanceId,
        expected: StateRevision,
        replacement: StateRecord,
    ) -> Result<StateRevision, StateStoreFailure> {
        self.exchanges += 1;
        if self.refused.contains(&self.exchanges) {
            return Err(StateStoreFailure::new(StateStoreFailureKind::Unavailable));
        }
        self.store.compare_exchange(instance, expected, replacement)
    }
    fn release(
        &mut self,
        instance: &InstanceId,
        expected: StateRevision,
    ) -> Result<(), StateStoreFailure> {
        self.store.release(instance, expected)
    }
    fn list(&mut self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        self.store.list()
    }
    fn turn(&self, instance: &InstanceId) -> Result<InstanceTurn, StateStoreFailure> {
        self.store.turn(instance)
    }
}

/// The write that ends a suspended Instance was tried once, after the machine had been read and
/// released: one failure threw the capture away, and the caller was not told that the sandbox had
/// ended. The third exchange is that write, after the launch's and the one that begins it.
#[test]
fn a_capture_outlives_a_failed_write_of_its_record_or_says_the_instance_has_ended() {
    for (refused, sealed) in [(3..=3, true), (3..=99, false)] {
        let root = tempfile::tempdir().expect("root");
        let store = Refusing {
            store: MemoryStateStore::new(),
            exchanges: 0,
            refused,
        };
        let backend = Capturing(TestBackend::new(Mode::Happy).0, None);
        let mut engine = Engine::with_state_store(backend, store);
        launch(&mut engine, 'a');
        let request = suspend_request('a', 'b');
        match suspend(&mut engine, &Suspensions::at(root.path()), &request) {
            Ok(suspended) => assert!(sealed && suspended.sealed_bytes == 18),
            Err(failure) => assert!(!sealed && failure.ended(), "{failure:?}"),
        }
    }
}

/// The machine was read and its release did not complete, which threw the capture away: the
/// machine was gone, and nothing had been sealed.
#[test]
fn a_capture_is_sealed_and_resumes_when_the_release_did_not_complete() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let store = MemoryStateStore::new();
    let mut engine = self::engine(TestBackend::new(Mode::CleanupFailsOnce).0, &store);
    let suspension = suspended(&mut engine, &suspensions, 'a', 'b');
    assert!(!suspension.receipt.cleanup().is_complete());
    assert_eq!(suspension.sealed_bytes, 18);
    resume(&mut engine, &suspensions, &resuming(&suspension, 'c')).expect("resumed");
}

/// The note that the Suspension is spent could not be written, and it was then not destroyed
/// either, although no sweep looks at one without that note.
#[test]
fn a_resumed_suspension_is_destroyed_when_it_cannot_be_marked_as_spent() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let store = MemoryStateStore::new();
    let mut engine = happy(&store);
    let suspension = suspended(&mut engine, &suspensions, 'a', 'b');

    // The machine runs and its process died before it said so.
    let request = resuming(&suspension, 'c');
    let mut claim = suspensions.claim_for(&request).expect("claim");
    let id = claim.id();
    claim.write(&Mark::of(&request)).expect("marked");
    let opened = suspensions.open(&claim, &request).expect("opened");
    engine
        .launch_machine(opened.launch(&request))
        .expect("launched");
    drop((opened, claim));

    // The same mark, in a file already as long as its filesystem lets one be.
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open(suspensions.claim_path(id))
        .expect("the claim");
    let mut length = full.metadata().expect("its length").len();
    for bit in (0..63).rev() {
        if full.set_len(length + (1 << bit)).is_ok() {
            length += 1 << bit;
        }
    }

    resume(&mut engine, &suspensions, &request).expect("the machine is still answered");
    assert!(
        matches!(
            suspensions.header(&suspension.suspension_id),
            Err(SuspensionFailure::Unknown)
        ),
        "its memory must not stay sealed"
    );
}

/// Both failures were one, so a caller could not tell a sandbox that runs on from one that ended.
#[test]
fn a_store_that_refuses_the_members_says_the_instance_has_ended() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let mut engine = happy(&MemoryStateStore::new());
    launch(&mut engine, 'a');
    let store = root.path().join(crate::file_store::SUSPENSION_DIRECTORY);
    fs::create_dir_all(&store).expect("store");
    let request = suspend_request('a', 'b');

    // A file where a directory belongs fails the step that needs the directory.
    fs::write(store.join("staging"), b"").expect("no staging");
    let failure = suspend(&mut engine, &suspensions, &request).expect_err("not staged");
    assert!(matches!(failure, SuspensionFailure::Store(_)) && !failure.ended());
    fs::remove_file(store.join("staging")).expect("staging");

    // A torn host key refuses every seal, which the machine must not have ended to learn.
    let key = root.path().join(crate::file_store::SUSPENSION_KEY_FILE);
    fs::write(&key, b"torn").expect("a torn key");
    let failure = suspend(&mut engine, &suspensions, &request).expect_err("no host key");
    assert!(matches!(failure, SuspensionFailure::Store(_)) && !failure.ended());
    fs::remove_file(&key).expect("no key");

    fs::write(store.join("kept"), b"").expect("no sidecars");
    let failure = suspend(&mut engine, &suspensions, &request).expect_err("not sealed");
    assert!(matches!(failure, SuspensionFailure::Unsealed(_)) && failure.ended());
}

/// The disk ran full during the read or the seal, after the machine had ended, and the sandbox
/// was lost to it.
#[test]
fn a_machine_the_disk_has_no_room_for_is_refused_and_runs_on() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let full = Some(BackendFailureKind::CapacityExhausted);
    let backend = Capturing(TestBackend::new(Mode::Happy).0, full);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    launch(&mut engine, 'a');
    let failure =
        suspend(&mut engine, &suspensions, &suspend_request('a', 'b')).expect_err("no room");
    assert!(matches!(failure, SuspensionFailure::Store(_)) && !failure.ended());
    let shape = engine.recorded_shape(&instance('a')).expect("read");
    assert!(shape.is_some(), "the record still names a running machine");
}
