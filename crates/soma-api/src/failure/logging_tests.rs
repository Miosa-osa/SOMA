use super::*;

#[test]
fn a_server_failure_names_its_cause_on_the_log() {
    let failure = ManagedFailure::StateStore(StateStoreFailureKind::Corrupt);
    let line = refusal_line(&failure, managed_error(&failure)).expect("a 5xx is logged");
    assert!(line.contains("500 state_store_failure"), "{line}");
    assert!(line.contains("state store Corrupt"), "{line}");
}

/// A record a launch or teardown still holds is not the settled refusal a conflict is.
#[test]
fn an_unfinished_operation_is_a_retryable_conflict_with_its_own_code() {
    let between = managed_error(&ManagedFailure::State(ManagedStateError::RecoveryRequired));
    assert_eq!(
        (
            between.status(),
            between.body().code,
            between.body().retryable
        ),
        (409, "operation_in_progress", true)
    );
    let settled = managed_error(&ManagedFailure::State(ManagedStateError::OperationConflict));
    assert_eq!(
        (
            settled.status(),
            settled.body().code,
            settled.body().retryable
        ),
        (409, "state_conflict", false)
    );
}

#[test]
fn a_full_host_is_a_retryable_capacity_refusal() {
    let full = managed_error(&ManagedFailure::Backend(
        soma::BackendFailureKind::CapacityExhausted,
    ));
    assert_eq!(
        (full.status(), full.body().code, full.body().retryable),
        (503, "capacity_exhausted", true)
    );
    let rejected = managed_error(&ManagedFailure::Backend(
        soma::BackendFailureKind::WorkloadRejected,
    ));
    assert_eq!(
        (rejected.status(), rejected.body().code),
        (400, "workload_rejected")
    );
}

/// A placer must tell a size it should not have offered from any other refused request.
#[test]
fn a_shape_the_generation_cannot_give_has_its_own_code() {
    let misfit = managed_error(&ManagedFailure::Backend(
        soma::BackendFailureKind::ShapeMisfit,
    ));
    assert_eq!(
        (misfit.status(), misfit.body().code, misfit.body().retryable),
        (422, "generation_does_not_fit", false)
    );
}

#[test]
fn a_refusal_of_the_callers_request_names_its_cause_on_the_log() {
    let failure = ManagedFailure::Backend(soma::BackendFailureKind::WorkloadRejected);
    let line = refusal_line(&failure, managed_error(&failure)).expect("a 4xx is logged");
    assert!(line.contains("400 workload_rejected"), "{line}");
    assert!(line.contains("backend WorkloadRejected"), "{line}");
}

#[test]
fn an_absent_resource_is_not_logged() {
    let failure = ManagedFailure::State(ManagedStateError::MachineNotFound);
    assert_eq!(managed_error(&failure).status(), 404);
    assert_eq!(refusal_line(&failure, managed_error(&failure)), None);
}
