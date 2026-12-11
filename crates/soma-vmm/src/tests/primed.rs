//! Portable state-machine tests for two-stage `Machine::prepare` -> `Machine::claim`.

use crate::{
    ClaimResources, CleanupEvidence, DeclaredDevices, FailureKind, FailurePhase, Generation,
    GenerationId, InstanceId, Launch, Machine, Milestone, OperationId, Recovery,
};

use super::{
    fixtures::{execute, launch, machine_spec, stop},
    platform::{DeterministicPlatform, TestStage},
};

#[test]
fn prepare_then_claim_reaches_ready_and_serves_execute_and_stop() {
    let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
    let req = launch();

    machine
        .prepare(req.generation().clone())
        .expect("identity-free sterile prepare succeeds");

    let ready = machine
        .claim(req.clone(), ClaimResources::default())
        .expect("matching claim reaches ready");
    assert_eq!(
        ready.milestones(),
        &[
            Milestone::RequestAccepted,
            Milestone::ArtifactsVerified,
            Milestone::MachineRestored,
            Milestone::GuestAuthenticated,
            Milestone::GenerationAcknowledged,
            Milestone::IdentityRepaired,
            Milestone::NetworkRepaired,
            Milestone::FirstCommandSucceeded,
            Milestone::Ready,
        ]
    );
    assert_eq!(ready.machine(), machine_spec());

    let executed = machine
        .execute(execute([4; 16]))
        .expect("claimed machine serves commands");
    assert_eq!(executed.stdout(), b"execution-1");

    let stopped = machine
        .stop(stop([5; 16]))
        .expect("claimed machine stops cleanly");
    assert_eq!(stopped.cleanup(), CleanupEvidence::Complete);
}

#[test]
fn parked_prepared_machine_refuses_tenant_operations_before_claim() {
    let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
    let req = launch();
    machine
        .prepare(req.generation().clone())
        .expect("prepare succeeds");

    assert_eq!(
        machine
            .prepare(req.generation().clone())
            .expect_err("second prepare refused")
            .kind(),
        FailureKind::InvalidLifecycle
    );
    assert_eq!(
        machine
            .launch(req.clone())
            .expect_err("cold launch refused once prepared")
            .kind(),
        FailureKind::InvalidLifecycle
    );
    assert_eq!(
        machine
            .execute(execute([4; 16]))
            .expect_err("execute refused before claim")
            .kind(),
        FailureKind::InvalidLifecycle
    );
    assert_eq!(
        machine
            .pause(req.instance_id())
            .expect_err("pause refused before claim")
            .kind(),
        FailureKind::InvalidLifecycle
    );
    assert_eq!(
        machine
            .resume(req.instance_id())
            .expect_err("resume refused before claim")
            .kind(),
        FailureKind::InvalidLifecycle
    );
    assert_eq!(
        machine
            .stop(stop([5; 16]))
            .expect_err("stop refused before claim")
            .kind(),
        FailureKind::InvalidLifecycle
    );

    // None of the lifecycle refusals corrupt the parked machine; a valid claim still succeeds.
    machine
        .claim(req, ClaimResources::default())
        .expect("valid claim after refused operations succeeds");
}

#[test]
fn claim_without_prepare_is_refused() {
    let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
    let failure = machine
        .claim(launch(), ClaimResources::default())
        .expect_err("claim requires a prior prepare");
    assert_eq!(failure.kind(), FailureKind::InvalidLifecycle);
}

#[test]
fn claim_rejects_mismatched_generation_or_huge_pages_and_discards_parked_vm() {
    let base = launch();
    let other_gen = Generation::new(
        GenerationId::new([9; 32]).expect("other generation"),
        machine_spec(),
        DeclaredDevices::new(true, true),
    );
    let wrong_generation = Launch::new(base.operation_id(), base.instance_id(), other_gen);
    let huge_pages_claim = base.clone().with_huge_pages(true);

    for bad in [wrong_generation, huge_pages_claim] {
        let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
        machine
            .prepare(base.generation().clone())
            .expect("prepare succeeds");
        let failure = machine
            .claim(bad, ClaimResources::default())
            .expect_err("incompatible claim must fail closed");
        assert_eq!(failure.kind(), FailureKind::RestoreFailed);
        assert_eq!(failure.recovery(), Recovery::DoNotRetry);
        assert_eq!(failure.cleanup(), CleanupEvidence::Complete);

        // Single-use invariant: a failed claim permanently destroys the worker.
        let retry = Launch::new(
            OperationId::new([8; 16]).expect("op"),
            InstanceId::new([7; 16]).expect("inst"),
            base.generation().clone(),
        );
        assert_eq!(
            machine
                .claim(retry, ClaimResources::default())
                .expect_err("failed worker must never be re-claimed")
                .kind(),
            FailureKind::InvalidLifecycle
        );
    }
}

#[test]
fn failed_prepare_or_failed_claim_cannot_be_reclaimed() {
    let req = launch();

    let mut failed_prep =
        Machine::with_platform(DeterministicPlatform::failing_at(TestStage::Restore));
    let prep_err = failed_prep
        .prepare(req.generation().clone())
        .expect_err("prepare failure reported");
    assert_eq!(prep_err.kind(), FailureKind::RestoreFailed);
    assert_eq!(prep_err.phase(), FailurePhase::Restore);
    assert_eq!(prep_err.cleanup(), CleanupEvidence::Complete);
    assert_eq!(
        failed_prep
            .claim(req.clone(), ClaimResources::default())
            .expect_err("failed prepare cannot be claimed")
            .kind(),
        FailureKind::InvalidLifecycle
    );

    let mut failed_claim =
        Machine::with_platform(DeterministicPlatform::failing_at(TestStage::IdentityRepair));
    failed_claim
        .prepare(req.generation().clone())
        .expect("prepare succeeds");
    let claim_err = failed_claim
        .claim(req.clone(), ClaimResources::default())
        .expect_err("readiness failure rolls back claim");
    assert_eq!(claim_err.kind(), FailureKind::IdentityRepairFailed);
    assert_eq!(claim_err.cleanup(), CleanupEvidence::Complete);

    let second = Launch::new(
        OperationId::new([9; 16]).expect("op"),
        InstanceId::new([6; 16]).expect("inst"),
        req.generation().clone(),
    );
    assert_eq!(
        failed_claim
            .claim(second, ClaimResources::default())
            .expect_err("worker cannot be reused after readiness failure")
            .kind(),
        FailureKind::InvalidLifecycle
    );
}

#[test]
fn abort_prepared_discards_parked_vm_and_prevents_subsequent_claim() {
    let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
    let req = launch();
    machine
        .prepare(req.generation().clone())
        .expect("prepare succeeds");
    machine.abort_prepared();
    assert_eq!(
        machine
            .claim(req, ClaimResources::default())
            .expect_err("aborted prepared worker refuses claim")
            .kind(),
        FailureKind::InvalidLifecycle
    );
}

#[test]
fn identical_claim_replay_is_idempotent_while_second_operation_is_refused() {
    let mut machine = Machine::with_platform(DeterministicPlatform::healthy());
    let req = launch();
    machine
        .prepare(req.generation().clone())
        .expect("prepare succeeds");
    let first = machine
        .claim(req.clone(), ClaimResources::default())
        .expect("first claim succeeds");
    let replay = machine
        .claim(req.clone(), ClaimResources::default())
        .expect("exact claim replay returns original receipt");
    assert_eq!(replay, first);

    let second = Launch::new(
        OperationId::new([0xaa; 16]).expect("op"),
        req.instance_id(),
        req.generation().clone(),
    );
    assert_eq!(
        machine
            .claim(second, ClaimResources::default())
            .expect_err("distinct claim operation refused")
            .kind(),
        FailureKind::InvalidLifecycle
    );
}
