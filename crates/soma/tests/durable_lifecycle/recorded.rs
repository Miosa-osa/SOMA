use soma::{
    Capabilities, Engine, InstanceId, LaunchMachineRequest, MachineName, MachineShape,
    ManagedFailure, ManagedStateError, MemoryStateStore, OciImage, SandboxPhase, StateRecord,
    StateStore as _, StopMachineRequest, VolumeAttachment,
};

use crate::{
    fixtures::{FailingCasStore, instance, operation},
    settlement::{request, stopped},
    support::{Mode, TestBackend},
};

/// A caller that kept no shape restores a stopped Instance with the one its record holds, and a
/// shape computed afresh that differs is still refused.
#[test]
fn a_stopped_instance_restores_with_the_shape_its_record_holds() {
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, MemoryStateStore::new());
    let owner = MachineName::parse("tenant-a").expect("owner");
    let image = || OciImage::parse("node:22").expect("image");
    let launched = MachineShape::new(2, 2_048, 8_192)
        .expect("shape")
        .with_capabilities(Capabilities::unspecified().with_network_access());
    assert_eq!(engine.recorded_shape(&instance()).expect("read"), None);
    engine
        .launch_machine(
            LaunchMachineRequest::new(operation('1'), instance(), image(), launched.clone())
                .with_name(owner.clone()),
        )
        .expect("launch");
    engine
        .stop_machine(StopMachineRequest::new(operation('2'), instance()))
        .expect("stop");

    let recomputed = MachineShape::new(1, 2_048, 8_192)
        .expect("shape")
        .with_capabilities(Capabilities::unspecified().with_network_access());
    assert_eq!(
        engine
            .restore_machine(
                LaunchMachineRequest::new(operation('3'), instance(), image(), recomputed)
                    .with_name(owner.clone()),
                &operation('a'),
            )
            .expect_err("a shape that drifted is refused"),
        ManagedFailure::State(ManagedStateError::OperationConflict),
    );

    let recorded = engine
        .recorded_shape(&instance())
        .expect("read")
        .expect("a stopped Instance records its shape");
    assert_eq!(recorded, launched);
    engine
        .restore_machine(
            LaunchMachineRequest::new(operation('4'), instance(), image(), recorded)
                .with_name(owner),
            &operation('a'),
        )
        .expect("the recorded shape restores");
}

/// Whoever opens a volume makes an unfinished restore of its sandbox impossible to undo, so the
/// record has to tell one from a start on the present disk, which is repeated under its volume.
#[test]
fn only_an_unfinished_restore_reads_as_one() {
    let volume = [7; 16];
    let store = FailingCasStore::new([5]);
    stopped(&store);
    let (backend, _) = TestBackend::new(Mode::Happy);
    let mut engine = Engine::with_state_store(backend, store);
    assert_eq!(engine.unfinished_restores(&volume), Ok(Vec::new()));
    engine
        .restore_machine(request('3'), &operation('a'))
        .expect_err("the restore is left unfinished");
    assert_eq!(engine.unfinished_restore(&instance(), &volume), Ok(true));
    assert_eq!(engine.unfinished_restores(&volume), Ok(vec![instance()]));

    let mut store = MemoryStateStore::new();
    stopped(&store);
    let (backend, _) = TestBackend::new(Mode::RollbackIncomplete);
    let mut engine = Engine::with_state_store(backend, store.clone());
    engine
        .launch_machine(
            request('3')
                .with_keep_alive(true)
                .with_volume(VolumeAttachment::new(volume, "/volumes/7")),
        )
        .expect_err("the start is left unfinished");
    let phase = engine.list_machines().expect("listed")[0].phase();
    assert_eq!(phase, SandboxPhase::Launching);
    assert_eq!(engine.unfinished_restore(&instance(), &volume), Ok(false));

    let unreadable = StateRecord::from_bytes(b"not a machine record".to_vec()).expect("record");
    let named = InstanceId::new("0b".repeat(16)).expect("identity");
    store.create(&named, unreadable).expect("written");
    assert_eq!(engine.unfinished_restores(&volume), Ok(vec![named]));
}
