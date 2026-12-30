#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use crate::sandbox::MemoryError;
use crate::{FailureKind, InstanceId, Machine, Recovery};

use super::{
    fixtures::{execute, launch, stop},
    platform::{DeterministicPlatform, TestStage},
};

#[test]
fn only_the_owned_instance_can_pause_and_it_can_still_be_stopped() {
    let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
    let instance = launch().instance_id();
    assert_eq!(
        machine.pause(instance).unwrap_err().kind(),
        FailureKind::InvalidLifecycle
    );
    machine.launch(launch()).unwrap();
    let wrong = InstanceId::new([0xaa; 16]).unwrap();
    assert_eq!(
        machine.pause(wrong).unwrap_err().kind(),
        FailureKind::InstanceMismatch
    );

    machine.pause(instance).unwrap();
    let refusal = machine.execute(execute([0x42; 16])).unwrap_err();
    assert_eq!(refusal.kind(), FailureKind::InvalidLifecycle);
    assert_eq!(
        machine.pause(wrong).unwrap_err().kind(),
        FailureKind::InstanceMismatch
    );
    machine.pause(instance).unwrap();
    machine.stop(stop([0x43; 16])).unwrap();
}

/// The owner of a jailed machine gives up on a worker that answers this with a failure.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn a_paused_machine_answers_about_its_memory_and_can_be_resumed() {
    let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
    let instance = launch().instance_id();
    machine.launch(launch()).unwrap();
    let running = machine.memory(instance, None).unwrap();
    machine.pause(instance).unwrap();
    assert_eq!(machine.memory(instance, None).unwrap(), running);
    assert_eq!(
        machine.memory(instance, Some(512 << 20)).unwrap(),
        Err(MemoryError::Busy)
    );
    machine.resume(instance).unwrap();
    machine.execute(execute([0x4d; 16])).unwrap();
}

#[test]
fn a_failed_platform_pause_cannot_be_replayed_as_success() {
    let mut machine = Machine::with_platform(DeterministicPlatform::failing_at(TestStage::Pause));
    let instance = launch().instance_id();
    machine.launch(launch()).unwrap();
    assert_eq!(
        machine.pause(instance).unwrap_err().kind(),
        FailureKind::PauseFailed
    );
    assert_eq!(
        machine.pause(instance).unwrap_err().kind(),
        FailureKind::InvalidLifecycle
    );
    machine.stop(stop([0x43; 16])).unwrap();
}

/// A pause that was taken back is told apart from one nobody can vouch for.
#[test]
fn a_guest_that_was_slow_to_stop_keeps_serving() {
    let mut machine =
        Machine::with_platform(DeterministicPlatform::failing_at(TestStage::PauseNotTaken));
    let instance = launch().instance_id();
    machine.launch(launch()).unwrap();
    for operation in [0x4a, 0x4b] {
        assert_eq!(
            machine.pause(instance).unwrap_err().kind(),
            FailureKind::PauseNotTaken
        );
        assert!(!machine.is_lost());
        machine.execute(execute([operation; 16])).unwrap();
    }
    machine.stop(stop([0x4c; 16])).unwrap();
}

#[test]
fn resume_reuses_the_owned_machine_and_rejects_a_foreign_instance() {
    let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
    let instance = launch().instance_id();
    machine.launch(launch()).unwrap();
    machine.pause(instance).unwrap();
    let wrong = InstanceId::new([0xaa; 16]).unwrap();
    assert_eq!(
        machine.resume(wrong).unwrap_err().kind(),
        FailureKind::InstanceMismatch
    );
    machine.resume(instance).unwrap();
    machine.resume(instance).unwrap();
    machine.execute(execute([0x44; 16])).unwrap();
    machine.stop(stop([0x45; 16])).unwrap();
}

#[test]
fn failed_resume_stays_reclaimable_and_is_not_replayed_as_success() {
    let mut machine = Machine::with_platform(DeterministicPlatform::failing_at(TestStage::Resume));
    let instance = launch().instance_id();
    machine.launch(launch()).unwrap();
    machine.pause(instance).unwrap();
    assert_eq!(
        machine.resume(instance).unwrap_err().kind(),
        FailureKind::ResumeFailed
    );
    assert_eq!(
        machine.resume(instance).unwrap_err().kind(),
        FailureKind::InvalidLifecycle
    );
    machine.stop(stop([0x43; 16])).unwrap();
}

/// A command that certainly started nothing is told apart from one nobody can vouch for.
#[test]
fn a_refused_command_keeps_the_machine_serving() {
    for (stage, kind) in [
        (TestStage::CommandRefused, FailureKind::CommandRefused),
        (TestStage::AgentOutdated, FailureKind::GuestAgentOutdated),
    ] {
        let mut machine = Machine::with_platform(DeterministicPlatform::failing_at(stage));
        machine.launch(launch()).unwrap();
        for operation in [0x48, 0x49] {
            let refused = machine.execute(execute([operation; 16])).unwrap_err();
            assert_eq!(refused.kind(), kind);
            assert_eq!(refused.recovery(), Recovery::DoNotRetry);
            assert!(!machine.is_lost());
        }
        machine.pause(launch().instance_id()).unwrap();
        machine.stop(stop([0x47; 16])).unwrap();
    }
}

/// A worker ends with a machine that is lost, so a refusal and a launch that failed are not that.
#[test]
fn only_an_operation_that_ended_a_ready_machine_loses_it() {
    let instance = launch().instance_id();
    for stage in [TestStage::UserExecute, TestStage::Pause, TestStage::Resume] {
        let mut machine = Machine::with_platform(DeterministicPlatform::failing_at(stage));
        machine.launch(launch()).unwrap();
        machine
            .pause(InstanceId::new([0xaa; 16]).unwrap())
            .unwrap_err();
        assert!(!machine.is_lost(), "a refusal leaves the machine");
        match stage {
            TestStage::UserExecute => drop(machine.execute(execute([0x46; 16])).unwrap_err()),
            TestStage::Pause => drop(machine.pause(instance).unwrap_err()),
            _ => {
                machine.pause(instance).unwrap();
                assert!(!machine.is_lost());
                machine.resume(instance).unwrap_err();
            }
        }
        assert!(machine.is_lost());
        machine.stop(stop([0x47; 16])).unwrap();
        assert!(!machine.is_lost());
    }

    let mut machine = Machine::with_platform(DeterministicPlatform::failing_at(TestStage::Restore));
    machine.launch(launch()).unwrap_err();
    assert!(!machine.is_lost(), "nothing was ever there to lose");
}
