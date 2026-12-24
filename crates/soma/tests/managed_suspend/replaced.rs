//! What a create leaves of the record it takes the place of, when it fails.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use soma::{
    DestroyMachineRequest, Engine, LaunchMachineRequest, MachineRelease, MachineShape, OciImage,
    TerminalStatus,
};

use super::{
    Capturing, launch, operation,
    support::{Mode, TestBackend},
    suspend,
};

/// A create may take the place of a record that is kept for checkpoints. When it then failed, its
/// own record was released whatever the earlier machine had published, and the owner with it.
#[test]
fn a_create_that_fails_over_a_kept_record_keeps_the_instance() {
    let (inner, _) = TestBackend::new(Mode::LaunchFailure);
    let (healthy, _) = TestBackend::new(Mode::Happy);
    let store = soma::MemoryStateStore::new();
    let checkpoints = Arc::new(AtomicBool::new(true));
    let over = |inner| {
        let backend = Capturing {
            inner,
            fails: None,
            checkpoints: Arc::clone(&checkpoints),
            releases: std::collections::VecDeque::new(),
        };
        Engine::with_state_store(backend, store.clone())
    };
    let mut engine = over(healthy);
    let instance = launch(&mut engine);
    let suspended = engine
        .suspend_machine(&suspend(&instance, '5'))
        .expect("suspended");
    let create = |digit| {
        LaunchMachineRequest::new(
            operation(digit),
            instance.clone(),
            OciImage::parse("node:22").expect("image"),
            MachineShape::new(1, 1_024, 8_192).expect("shape"),
        )
    };

    // Refused before anything was built: the record is as it was.
    engine
        .launch_machine(create('7').with_require_prepared(true))
        .expect_err("the backend has no prepared machine");
    assert_eq!(
        engine.suspend_machine(&suspend(&instance, '5')),
        Ok(suspended)
    );

    let mut failing = over(inner);
    failing
        .launch_machine(create('8'))
        .expect_err("the launch fails after its record is written");
    assert_eq!(failing.release_machine(&instance), Ok(MachineRelease::Kept));
    // Nor does a destroy of it end what still has checkpoints.
    let destroy = || DestroyMachineRequest::new(operation('9'), instance.clone());
    for (kept, status, release) in [
        (true, TerminalStatus::Stopped, MachineRelease::Kept),
        (false, TerminalStatus::Destroyed, MachineRelease::Released),
    ] {
        checkpoints.store(kept, Ordering::SeqCst);
        let ended = failing
            .destroy_machine_unless_kept(destroy(), || Ok(kept))
            .expect("ended");
        assert_eq!(ended.receipt().terminal_status(), &status);
        assert_eq!(failing.release_machine(&instance), Ok(release));
    }
}
