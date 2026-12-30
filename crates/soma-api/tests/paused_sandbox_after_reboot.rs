//! Who a paused sandbox belongs to after a reboot cleared the owner records (ADR 0120).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::{
    owners::{Owners, Resource},
    retention::TerminalRecords as _,
};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, as_tenant, call};

const OWNER: &str = "tenant-a";
const OTHER: &str = "tenant-b";
const CHECKPOINT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OPERATION: &str = "cccccccccccccccccccccccccccccccc";

/// A host that has the record of the owner's paused sandbox again, and no record of its owner.
fn rebooted() -> FakeFacade {
    let record = SandboxEntry::new(
        InstanceId::new(FIXTURE_INSTANCE_ID).expect("instance"),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Absent,
    );
    let mut facade = FakeFacade::new(Mode::Succeed).holding(vec![record]);
    facade
        .owners
        .claim(Resource::Sandbox, FIXTURE_INSTANCE_ID, OWNER)
        .expect("claim");
    facade.checkpoints.publish(CHECKPOINT);
    facade.checkpoints.recorded_shape =
        Some(soma::MachineShape::new(2, 2_048, 8_192).expect("shape"));
    facade.reconcile_owners(&mut None);
    facade.owners = Owners::in_memory();
    facade
}

#[test]
fn a_paused_sandbox_is_resumed_by_the_tenant_it_belongs_to_and_no_other() {
    let mut facade = rebooted();
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/restore");
    let body = format!(
        r#"{{"operation_id":"{OPERATION}","checkpoint_id":"{CHECKPOINT}","image":"node:22"}}"#
    );

    let (status, answer) = call(&mut facade, &as_tenant(OTHER, "POST", &path, &body));
    assert_eq!(status, 404, "{answer}");
    assert!(facade.checkpoints.restored.is_empty());
    let (status, answer) = call(&mut facade, &as_tenant(OWNER, "POST", &path, &body));
    assert_eq!(status, 200, "{answer}");
    let get = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}");
    let (status, answer) = call(&mut facade, &as_tenant(OWNER, "GET", &get, ""));
    assert_eq!(
        status, 200,
        "the resumed sandbox is its own again: {answer}"
    );
}

/// A volume is attached before the sandbox is started, so the attach is the first to ask.
#[test]
fn a_volume_is_attached_to_a_paused_sandbox_for_its_own_tenant_and_no_other() {
    let mut facade = rebooted();
    let attach = |tenant: &str| {
        let body = format!(
            r#"{{"operation_id":"{OPERATION}","instance_id":"{FIXTURE_INSTANCE_ID}","volume_id":"{CHECKPOINT}","request_fingerprint":"{OPERATION}{OPERATION}","size_class_gib":10,"generation_id":"{OPERATION}{OPERATION}","tenant":"{tenant}"}}"#
        );
        as_tenant(tenant, "POST", "/v1/volumes/attach", &body)
    };

    let (status, answer) = call(&mut facade, &attach(OTHER));
    assert_eq!(status, 404, "{answer}");
    let (status, answer) = call(&mut facade, &attach(OWNER));
    assert_eq!(status, 200, "{answer}");
}
