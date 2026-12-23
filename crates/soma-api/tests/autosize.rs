//! What becomes of a sandbox's sizing range while the sandbox cannot be read.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::autosize::{Policy, set, tick, view};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified};

#[test]
fn a_range_is_kept_while_the_host_holds_the_stopped_sandbox_and_dropped_after() {
    let instance = InstanceId::new("6".repeat(32)).expect("instance");
    let policy = Policy {
        min_cpu: 1,
        max_cpu: 8,
        min_memory_mb: 2_048,
        max_memory_mb: 16_384,
    };
    set(&instance, Some(policy));
    let stopped = SandboxEntry::new(
        instance.clone(),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Absent,
    );

    let mut facade = FakeFacade::new(Mode::Succeed).holding(vec![stopped]);
    facade.stopped = true;
    tick(&mut facade, &instance);
    assert_eq!(view(&instance).policy, Some(policy));

    let mut facade = facade.holding(Vec::new());
    tick(&mut facade, &instance);
    assert!(!view(&instance).enabled);
}

#[test]
fn a_sandbox_that_could_not_be_reached_is_not_reported_as_gone() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/autosize");
    let (status, body) = call(&mut facade, &identified("GET", &path, ""));
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["retryable"], true);
}
