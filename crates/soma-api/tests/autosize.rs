//! What becomes of a sandbox's sizing range while the sandbox cannot be read.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::autosize::{Policy, set, tick, view};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified, stating};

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

/// The controller keeps a stopped sandbox's range, so its owner must be able to see it and to
/// turn it off without starting the sandbox first.
#[test]
fn a_stopped_sandboxs_range_can_be_read_and_turned_off_but_not_set() {
    let instance = InstanceId::new(FIXTURE_INSTANCE_ID).expect("instance");
    set(
        &instance,
        Some(Policy {
            min_cpu: 1,
            max_cpu: 4,
            min_memory_mb: 1_024,
            max_memory_mb: 4_096,
        }),
    );
    let stopped = SandboxEntry::new(
        instance.clone(),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Absent,
    );
    let mut facade = FakeFacade::new(Mode::Succeed).holding(vec![stopped]);
    facade.stopped = true;
    let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/autosize");

    let (status, body) = call(&mut facade, &identified("GET", &path, ""));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["policy"]["max_cpu"], 4);

    let (status, body) = call(&mut facade, &identified("PUT", &path, r#"{"max_cpu":2}"#));
    assert_eq!(status, 409, "{body}");
    assert_eq!(view(&instance).policy.map(|policy| policy.max_cpu), Some(4));

    let (status, body) = call(
        &mut facade,
        &identified("PUT", &path, r#"{"enabled":false}"#),
    );
    assert_eq!(status, 200, "{body}");
    assert!(!view(&instance).enabled);

    // One the host no longer holds at all is still gone.
    let mut facade = facade.holding(Vec::new());
    let (status, _) = call(&mut facade, &identified("GET", &path, ""));
    assert_eq!(status, 404);
}

/// A suspension turns automatic sizing off for the capture. One that gave up waiting for its
/// sandbox captured nothing, so the sandbox keeps running under the range it had.
#[test]
fn a_suspension_that_gave_up_waiting_gives_the_range_back() {
    let instance = InstanceId::new("7".repeat(32)).expect("instance");
    let policy = Policy {
        min_cpu: 1,
        max_cpu: 4,
        min_memory_mb: 1_024,
        max_memory_mb: 4_096,
    };
    set(&instance, Some(policy));
    let mut facade = FakeFacade::new(Mode::TurnBusy);
    let path = format!("/v1/sandboxes/{}/suspend", instance.as_str());

    let (status, body) = call(&mut facade, &stating("1.16", "POST", &path, ""));

    assert_eq!(status, 429, "{body}");
    assert_eq!(view(&instance).policy, Some(policy));
}
