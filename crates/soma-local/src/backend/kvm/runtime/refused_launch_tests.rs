//! What the rollback of a one-off launch does to the machine that already has its Instance.

use std::any::Any;

use soma::{
    BackendFailureKind, CleanupReason, LaunchRequest, OciDigest, OciPlatform, OperationId,
    WorkloadIdentity,
};

use super::*;
use crate::backend::kvm::{KvmBackend, host::Role};

fn one_off(host: &Host) -> KvmBackend {
    KvmBackend::owned_as(Role::Resident, Some(host.socket().into()), None).expect("backend")
}

/// The rollback ended the Host's record of the machine that runs under the id.
#[test]
fn a_launch_refused_before_it_claims_its_instance_leaves_the_one_that_has_it() {
    let host = Host::serve();
    let owner = host.connect();
    let held = instance('9');
    owner.register(&held, attempt(&held)).expect("the machine");
    let operation = OperationId::new("07".repeat(16)).expect("operation");
    let workload = WorkloadIdentity::new(
        OciDigest::parse(format!("sha256:{}", "0".repeat(64))).expect("digest"),
        OciPlatform::new("linux", "amd64", None).expect("platform"),
        None,
    );
    let shape = soma::MachineShape::new(1, 512, 1024).expect("shape");
    // No launch can use this one, so the launch is refused before it claims anything.
    let prepared: Box<dyn Any + Send> = Box::new(());
    let mut backend = one_off(&host);

    let refused = backend
        .launch(&LaunchRequest::new(
            &operation, &held, &workload, &prepared, &shape,
        ))
        .expect_err("refused");
    assert_eq!(refused.kind(), BackendFailureKind::WorkloadRejected);
    backend
        .release_for(&held, CleanupReason::Rollback)
        .expect("nothing to roll back");

    assert!(owner.is_live(&held), "the machine keeps its record");
}

#[test]
fn a_rollback_releases_only_an_instance_its_own_launch_claimed() {
    let host = Host::serve();
    let owner = host.connect();
    let operation = OperationId::new("08".repeat(16)).expect("operation");
    let (held, free) = (instance('a'), instance('b'));
    owner.register(&held, attempt(&held)).expect("the machine");
    let mut backend = one_off(&host);

    for (instance, claimed) in [(&held, false), (&free, true)] {
        backend.begin_claim(instance);
        let registered = backend.register(&operation, instance, attempt(instance));
        assert_eq!(registered.is_ok(), claimed);
        backend
            .release_for(instance, CleanupReason::Rollback)
            .expect("rolled back");
    }

    assert!(owner.is_live(&held));
    assert!(!owner.is_live(&free), "its own claim is released");
}
