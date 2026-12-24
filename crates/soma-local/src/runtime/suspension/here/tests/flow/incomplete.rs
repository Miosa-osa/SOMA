//! A suspension or a resume whose last step failed after the one that counts had succeeded.

use super::*;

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
