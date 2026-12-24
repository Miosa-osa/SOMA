use soma::{
    Capabilities, Engine, LaunchMachineRequest, MachineName, MachineShape, ManagedFailure,
    ManagedStateError, MemoryStateStore, OciImage, StopMachineRequest,
};

use crate::{
    fixtures::{instance, operation},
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
