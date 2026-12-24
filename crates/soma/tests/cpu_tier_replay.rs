//! A create replayed under its operation identity with the eco CPU tier added or removed is a
//! different request, so it is refused and never answered as the launch that ran (ADR 0101).

mod support;

use soma::{
    CpuTier, Engine, InstanceId, LaunchMachineRequest, MachineShape, ManagedFailure,
    ManagedStateError, OciImage, OperationId,
};
use support::{Mode, TestBackend};

fn launch(eco: bool) -> LaunchMachineRequest {
    LaunchMachineRequest::new(
        OperationId::new("1".repeat(32)).expect("operation"),
        InstanceId::new("22222222222222222222222222222222").expect("instance"),
        OciImage::parse("node:22").expect("image"),
        MachineShape::new(1, 1_024, 8_192).expect("shape"),
    )
    .with_cpu_tier(if eco { CpuTier::Eco } else { CpuTier::Shared })
}

#[test]
fn a_replay_that_changes_the_eco_tier_is_refused_in_both_directions() {
    for first in [false, true] {
        let (backend, calls) = TestBackend::new(Mode::Happy);
        let mut engine = Engine::new(backend);

        let ran = engine.launch_machine(launch(first)).expect("launch");
        let same = engine.launch_machine(launch(first)).expect("exact replay");
        let changed = engine
            .launch_machine(launch(!first))
            .expect_err("the machine that runs holds the tier of the first launch");

        assert_eq!(ran.receipt(), same.receipt());
        assert_eq!(
            changed,
            ManagedFailure::State(ManagedStateError::MachineAlreadyExists)
        );
        // Only the first request reached the backend's launch.
        let launches = calls
            .lock()
            .expect("call log poisoned")
            .iter()
            .filter(|call| **call == "launch")
            .count();
        assert_eq!(launches, 1);
    }
}
