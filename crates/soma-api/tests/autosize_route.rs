//! Reading, setting and turning off a sandbox's sizing range while its machine cannot answer.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
use soma_api::autosize::{Policy, set, view};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified};

/// The record of `instance`, as the host's listing has it.
fn recorded(instance: &InstanceId, liveness: SandboxLiveness) -> SandboxEntry {
    SandboxEntry::new(
        instance.clone(),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        liveness,
    )
}

/// The machine's host answers one caller at a time, so while a command runs it does not answer.
/// The range is stored here, and its owner could neither see it nor stop the sizing until then.
#[test]
fn a_busy_sandboxs_range_can_be_read_and_turned_off_but_not_set() {
    let instance = InstanceId::new("8".repeat(32)).expect("instance");
    let policy = Policy {
        min_cpu: 1,
        max_cpu: 4,
        min_memory_mb: 1_024,
        max_memory_mb: 4_096,
    };
    set(&instance, Some(policy));
    // The fake's machine is unreachable unless it is given a size to state.
    let mut facade =
        FakeFacade::new(Mode::Succeed).holding(vec![recorded(&instance, SandboxLiveness::Live)]);
    let path = format!("/v1/sandboxes/{}/autosize", instance.as_str());

    let (status, body) = call(&mut facade, &identified("GET", &path, ""));
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["policy"]["max_cpu"], 4);

    // Not reached is not gone, and nothing is set for a machine nobody could ask.
    let (status, body) = call(&mut facade, &identified("PUT", &path, r#"{"max_cpu":2}"#));
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["retryable"], true);
    assert_eq!(view(&instance).policy, Some(policy));

    let off = identified("PUT", &path, r#"{"enabled":false}"#);
    let (status, body) = call(&mut facade, &off);
    assert_eq!(status, 200, "{body}");
    assert!(!view(&instance).enabled);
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
    let mut facade =
        FakeFacade::new(Mode::Succeed).holding(vec![recorded(&instance, SandboxLiveness::Absent)]);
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
