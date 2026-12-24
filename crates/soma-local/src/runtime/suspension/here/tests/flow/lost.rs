//! A resume sent again after its process and its machine both died.

use super::*;

/// The machine was published and its process died before the Suspension was marked as spent. The
/// repeat was taken up, and the engine booted a second guest from the memory the first one ran.
#[test]
fn a_repeated_resume_starts_no_second_guest_once_its_machine_is_lost() {
    for names_suspension in [false, true] {
        let root = tempfile::tempdir().expect("root");
        let suspensions = Suspensions::at(root.path());
        let store = MemoryStateStore::new();
        let mut engine = happy(&store);
        let suspension = suspended(&mut engine, &suspensions, 'a', 'b');

        let first = resuming(&suspension, 'c');
        let mut claim = suspensions.claim_for(&first).expect("claim");
        claim.write(&Mark::of(&first)).expect("marked");
        if names_suspension {
            let opened = suspensions.open(&claim, &first).expect("opened");
            engine.launch_machine(opened.launch(&first)).expect("ran");
        } else {
            // What a build from before a resume named its Suspension recorded.
            launch(&mut engine, 'c');
        }
        drop(claim);

        let (gone, calls) = TestBackend::new(Mode::Crashed);
        let mut engine = self::engine(gone, &store);
        if !names_suspension {
            settle_interrupted(&mut engine, &suspensions);
        }
        let mut repeat = resuming(&suspension, 'c');
        repeat.keep_alive = true;
        assert!(matches!(
            resume(&mut engine, &suspensions, &repeat),
            Err(SuspensionFailure::Managed(ManagedFailure::State(
                ManagedStateError::MachineAlreadyExists
            )))
        ));
        // Nor does the refusal free the Suspension for a resume as another Instance.
        resume(&mut engine, &suspensions, &resuming(&suspension, 'e')).expect_err("spent or busy");
        let calls = calls.lock().expect("call log");
        assert!(!calls.contains(&"launch"), "{calls:?}");
    }
}

/// The repeat of a resume of unknown end failed, and its record then answered every later repeat
/// with that failure. The Suspension stayed busy until something released the record.
#[test]
fn a_resume_is_launched_again_over_the_failure_it_recorded() {
    let root = tempfile::tempdir().expect("root");
    let suspensions = Suspensions::at(root.path());
    let store = MemoryStateStore::new();
    let mut engine = happy(&store);
    let suspension = suspended(&mut engine, &suspensions, 'a', 'b');

    // Its process died after the mark, so nothing says what the first attempt did.
    let request = resuming(&suspension, 'c');
    let mut claim = suspensions.claim_for(&request).expect("claim");
    claim.write(&Mark::of(&request)).expect("marked");
    drop(claim);
    let mut failing = self::engine(TestBackend::new(Mode::LaunchFailure).0, &store);
    for _again in 0..2 {
        assert!(matches!(
            resume(&mut failing, &suspensions, &request),
            Err(SuspensionFailure::Managed(ManagedFailure::Operation(_)))
        ));
        assert!(is_busy(&resume(
            &mut engine,
            &suspensions,
            &resuming(&suspension, 'e')
        )));
    }
    resume(&mut engine, &suspensions, &request).expect("resumed");
}
