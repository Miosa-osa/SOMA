//! A sandbox whose machine is gone reads as stopped, with the reason (SOMA#220).
//!
//! The platform restarts an always-on sandbox it reads as stopped, which is how a crashed
//! desktop gets back up.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use support::{Call, FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified};

#[test]
fn a_sandbox_whose_machine_is_gone_reads_as_stopped_with_its_reason() {
    let mut facade = FakeFacade::new(Mode::Lost);
    let request = identified("GET", &format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}"), "");

    let (status, body) = call(&mut facade, &request);

    assert_eq!(status, 200);
    assert_eq!(body["result"]["state"], "stopped");
    assert_eq!(body["result"]["reason"], "machine_lost");
}

#[test]
fn a_running_sandbox_reads_with_no_reason() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let request = identified("GET", &format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}"), "");

    let (_, body) = call(&mut facade, &request);

    assert_eq!(body["result"]["state"], "ready");
    assert!(body["result"].get("reason").is_none());
}

/// SOMA#258: a guest shut down from inside reads as stopped, and says the guest did it, so the
/// platform tells a user's Shut down from a crash.
#[test]
fn a_sandbox_its_guest_shut_down_reads_as_stopped_by_the_guest() {
    let mut facade = FakeFacade::new(Mode::ShutDownByGuest);
    let request = identified("GET", &format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}"), "");

    let (status, body) = call(&mut facade, &request);

    assert_eq!(status, 200);
    assert_eq!(body["result"]["state"], "stopped");
    assert_eq!(body["result"]["reason"], "guest_shutdown");
}

#[test]
fn capacity_does_not_count_sandboxes_whose_machine_host_is_absent() {
    use soma::{BackendKind, InstanceId, SandboxEntry, SandboxLiveness, SandboxPhase};
    use soma_local::capacity::{HOST_RESERVE_MIB, HostCapacity};

    let live = SandboxEntry::new(
        InstanceId::new(FIXTURE_INSTANCE_ID).expect("fixture id"),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Live,
    );
    let dead = SandboxEntry::new(
        InstanceId::new("33333333333333333333333333333333").expect("dead id"),
        SandboxPhase::Active,
        BackendKind::LinuxKvm,
        None,
        SandboxLiveness::Absent,
    );
    let mut facade = FakeFacade::new(Mode::Succeed)
        .holding(vec![live, dead])
        .with_capacity(HostCapacity {
            cpus: 8,
            load_1m: Some(0.1),
            memory_total_mib: Some(32_768),
            memory_available_mib: Some(24_576),
            reserve_mib: HOST_RESERVE_MIB,
            state_disk: None,
            generation_disk: None,
        });
    let request = identified("GET", "/v1/capacity", "");

    let (status, body) = call(&mut facade, &request);

    assert_eq!(status, 200);
    assert_eq!(
        body["result"]["running_sandboxes"], 1,
        "a durable record whose machine host vanished must not be counted as running"
    );
    assert_eq!(
        facade.calls.iter().filter(|&&c| c == Call::List).count(),
        1,
        "GET /v1/capacity must scan the state store only once"
    );
}

#[test]
fn pausing_or_resuming_a_sandbox_that_is_not_running_names_the_sandbox_as_missing() {
    let mut facade = FakeFacade::new(Mode::NotFound);
    for transition in ["pause", "resume"] {
        let path = format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/{transition}");
        let (status, body) = call(&mut facade, &identified("POST", &path, ""));
        assert_eq!(status, 404, "{transition}: {body}");
        assert_eq!(body["error"]["code"], "machine_not_found", "{transition}");
    }
}
