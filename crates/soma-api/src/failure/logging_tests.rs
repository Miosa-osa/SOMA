use super::*;

#[test]
fn a_server_failure_names_its_cause_on_the_log() {
    let failure = ManagedFailure::StateStore(StateStoreFailureKind::Corrupt);
    let line = refusal_line(&failure, managed_error(&failure)).expect("a 5xx is logged");
    assert!(line.contains("500 state_store_failure"), "{line}");
    assert!(line.contains("state store Corrupt"), "{line}");
}

/// A record a launch or teardown still holds is not the settled refusal a conflict is, to a
/// request that states 1.18 or later. The code is new in 1.18, so every other request, and a
/// failure translated outside any request, keeps the code those callers match on.
#[test]
fn an_unfinished_operation_has_its_own_retryable_code_from_the_version_that_added_it() {
    use crate::{
        http::request::{Method, Request},
        version::API_VERSION_HEADER,
    };
    let answer = |state| {
        let error = managed_error(&ManagedFailure::State(state));
        (error.status(), error.body().code, error.body().retryable)
    };
    let between = || answer(ManagedStateError::RecoveryRequired);
    let stating = |stated: Option<&str>| {
        let headers = stated
            .map(|stated| (API_VERSION_HEADER.to_owned(), stated.to_owned()))
            .into_iter()
            .collect();
        Request::from_parts(Method::Get, "/v1/sandboxes".to_owned(), headers, Vec::new())
    };
    let before = (409, "state_conflict", false);
    let since = (409, "operation_in_progress", true);
    let refused = |kind| {
        let error = managed_error(&ManagedFailure::Backend(kind));
        (error.status(), error.body().code, error.body().retryable)
    };
    assert_eq!(between(), before, "no request is answered");
    for (stated, expected) in [
        (None, before),
        (Some("1"), before),
        // What 1.16 released is what a caller that states it is answered.
        (Some("1.16"), before),
        (Some("1.17"), before),
        (Some("not a version"), before),
        (Some("1.18"), since),
        (Some(" 1.19 "), since),
    ] {
        let answering = Answering::request(&stating(stated));
        assert_eq!(between(), expected, "{stated:?}");
        let [volume, machine] = if expected == since {
            [(409, "VolumeBusy", true), (429, "turn_busy", true)]
        } else {
            [(503, "backend_unavailable", false); 2]
        };
        assert_eq!(refused(BackendFailureKind::VolumeBusy), volume);
        assert_eq!(refused(BackendFailureKind::MachineBusy), machine);
        assert_eq!(answer(ManagedStateError::OperationConflict), before);
        // A request served inside another ends without ending the outer one.
        drop(Answering::request(&stating(Some("1.18"))));
        assert_eq!(between(), expected, "{stated:?} after an inner request");
        drop(answering);
        assert_eq!(between(), before, "{stated:?} does not outlive its request");
    }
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

/// A launch that a destroy or a stop claimed is over, and the identical create is then answered
/// with its recorded failure. Answered as a store conflict it read as something that clears on
/// its own, which sent its caller into a create that could never succeed.
#[test]
fn a_launch_a_termination_claimed_is_a_settled_refusal() {
    let error = run_kind_error(RunFailureKind::LaunchClaimed);
    assert_eq!(error.status(), 409);
    assert_eq!(error.body().code, "state_conflict");
    assert!(!error.body().retryable);
}

/// The source's own indentation was sent to the caller in the middle of the sentence.
#[test]
fn a_required_preparation_refusal_reads_as_one_sentence() {
    let error = backend_error(BackendFailureKind::PreparedNotOffered);
    assert!(
        !error.body().message.contains("  "),
        "{}",
        error.body().message
    );
}
