//! One exec through the runner's own door, for the two requests a machine must never be asked to run.
//!
//! The reported defect is here: a command over the guest protocol's field bound was admitted, and
//! the engine refused it only after it had taken the operation, which released the sandbox and
//! answered `502 AGENT_UNAVAILABLE`. A refused request now leaves the sandbox exactly where it was,
//! which is the property a caller can see.

use std::sync::{Arc, atomic::Ordering};

use soma::{BackendKind, MachineName, SandboxEntry, SandboxLiveness, SandboxPhase};

use super::{
    Runner,
    flow_tests::{Engine, call, runner},
};
use crate::runner::{ids::SandboxId, keys::tests::TENANT};

/// A sandbox this runner owns is recovered from the state store, so a request for it is addressed
/// here rather than answered with the `421` that names the runner whose tag the id carries.
async fn recovered_runner(engine: &Arc<Engine>) -> (Runner, SandboxId) {
    let runner = runner(engine, r#""*""#, "null");
    let id = SandboxId::mint(runner.config.host_tag);
    engine
        .listed
        .lock()
        .expect("listed")
        .push(SandboxEntry::new(
            id.instance_id().expect("instance"),
            SandboxPhase::Active,
            BackendKind::LinuxKvm,
            Some(MachineName::parse(format!("t-{TENANT}")).expect("label")),
            SandboxLiveness::Live,
        ));
    runner.recover_sandboxes().await;
    (runner, id)
}

#[tokio::test]
async fn an_oversize_command_is_refused_by_name_and_leaves_the_sandbox_usable() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = recovered_runner(&engine).await;
    let path = format!("/api/v1/sandboxes/{id}/exec");

    let command = format!("echo {}", "a".repeat(soma_guest::MAX_ARGUMENT_BYTES));
    let refused = call(
        &runner,
        http::Method::POST,
        &path,
        &serde_json::json!({"command": command}).to_string(),
    )
    .await;
    assert_eq!(refused.status, 413);
    let body: serde_json::Value = serde_json::from_slice(&refused.body).expect("JSON");
    assert_eq!(body["error"]["code"], "RUNNER_COMMAND_TOO_LARGE");
    assert_eq!(body["error"]["details"]["field"], "argument");
    assert_eq!(body["error"]["retryable"], false);
    assert_eq!(
        engine.execs.load(Ordering::SeqCst),
        0,
        "no machine may be asked to run a command the protocol will not carry"
    );

    let fine = call(&runner, http::Method::POST, &path, r#"{"command":"true"}"#).await;
    assert_eq!(fine.status, 200, "the sandbox survived the refusal");
    assert_eq!(engine.execs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_twelve_kilobyte_heredoc_reaches_the_machine() {
    // The shape ComputeSDK's cpu-burst bench sends: a 12 KB heredoc in one `command` string,
    // which this door refused at 4096 bytes.
    let engine = Arc::new(Engine::default());
    let (runner, id) = recovered_runner(&engine).await;
    let heredoc = format!(
        "cat > /tmp/w.js <<'EOF'\n{}\nEOF\nnode /tmp/w.js",
        "// x\n".repeat(2_400)
    );
    let answer = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/exec"),
        &serde_json::json!({"command": heredoc}).to_string(),
    )
    .await;
    assert_eq!(
        answer.status,
        200,
        "{}",
        String::from_utf8_lossy(&answer.body)
    );
    assert_eq!(engine.execs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_deadline_past_the_machine_bound_is_refused_by_name() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = recovered_runner(&engine).await;

    let refused = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/exec"),
        r#"{"command":"true","timeout":7200}"#,
    )
    .await;
    assert_eq!(refused.status, 400);
    let body: serde_json::Value = serde_json::from_slice(&refused.body).expect("JSON");
    assert_eq!(body["error"]["code"], "EXEC_TIMEOUT_UNSUPPORTED");
    assert_eq!(engine.execs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_command_the_machine_refused_leaves_the_sandbox_usable() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = recovered_runner(&engine).await;
    let path = format!("/api/v1/sandboxes/{id}/exec");
    *engine.exec_refusal.lock().expect("refusal") =
        Some(soma::BackendFailureKind::WorkloadRejected);

    let refused = call(&runner, http::Method::POST, &path, r#"{"command":"true"}"#).await;
    assert_eq!(refused.status, 400, "a refusal is not an outage");
    let body: serde_json::Value = serde_json::from_slice(&refused.body).expect("JSON");
    assert_eq!(body["error"]["code"], "WORKLOAD_REJECTED");
    assert_eq!(body["error"]["retryable"], false);

    let fine = call(&runner, http::Method::POST, &path, r#"{"command":"true"}"#).await;
    assert_eq!(fine.status, 200, "the sandbox survived the refusal");
    assert_eq!(engine.execs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_outdated_guest_agent_refuses_a_long_argument_by_name_and_keeps_the_sandbox() {
    // The backend reports a command its guest's agent cannot decode, refused with nothing sent.
    let engine = Arc::new(Engine::default());
    let (runner, id) = recovered_runner(&engine).await;
    let path = format!("/api/v1/sandboxes/{id}/exec");
    *engine.exec_refusal.lock().expect("refusal") =
        Some(soma::BackendFailureKind::GuestAgentOutdated);
    let heredoc = format!("cat > /tmp/w.js <<'EOF'\n{}\nEOF", "// x\n".repeat(2_400));

    let refused = call(
        &runner,
        http::Method::POST,
        &path,
        &serde_json::json!({"command": heredoc}).to_string(),
    )
    .await;
    assert_eq!(refused.status, 422);
    let body: serde_json::Value = serde_json::from_slice(&refused.body).expect("JSON");
    assert_eq!(body["error"]["code"], "GUEST_AGENT_OUTDATED");
    assert_eq!(body["error"]["retryable"], false);
    assert_eq!(body["error"]["details"]["sandbox_alive"], true);
    assert_eq!(
        body["error"]["details"]["limit"],
        soma_guest::LEVEL_TWO_ARGUMENT_BYTES
    );
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("captured again with a newer agent")),
        "{body}"
    );

    let fine = call(&runner, http::Method::POST, &path, r#"{"command":"true"}"#).await;
    assert_eq!(fine.status, 200, "the sandbox survived the refusal");
}

#[tokio::test]
async fn only_a_lost_machine_is_answered_as_an_agent_outage() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = recovered_runner(&engine).await;
    *engine.exec_refusal.lock().expect("refusal") = Some(soma::BackendFailureKind::GuestFailure);

    let lost = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/exec"),
        r#"{"command":"true"}"#,
    )
    .await;
    assert_eq!(lost.status, 502);
    let body: serde_json::Value = serde_json::from_slice(&lost.body).expect("JSON");
    assert_eq!(body["error"]["code"], "AGENT_UNAVAILABLE");
}

#[test]
fn a_refused_command_is_not_reported_as_an_agent_outage() {
    use soma::{BackendFailureKind, ManagedFailure};

    use super::outcome::failure_error;

    // Each of these is a property of the request rather than of the machine, so each answers its
    // own 4xx/5xx instead of sending the caller back to retry something that cannot succeed.
    for (kind, status, code) in [
        (
            BackendFailureKind::WorkloadRejected,
            400,
            "WORKLOAD_REJECTED",
        ),
        (
            BackendFailureKind::ResourceConflict,
            409,
            "RESOURCE_CONFLICT",
        ),
        (BackendFailureKind::Unsupported, 501, "BACKEND_UNSUPPORTED"),
        (
            BackendFailureKind::GuestAgentOutdated,
            422,
            "GUEST_AGENT_OUTDATED",
        ),
    ] {
        let error = failure_error(&ManagedFailure::Backend(kind));
        assert_eq!((error.status, error.code), (status, code), "{kind:?}");
        assert!(!error.retryable, "{kind:?} must not invite a retry");
    }

    // Nothing was done for this one, so it may be sent again. Its machine may be gone all the
    // same, so nothing is said of that.
    let busy = failure_error(&ManagedFailure::Backend(BackendFailureKind::MachineBusy));
    assert_eq!((busy.status, busy.code), (429, "SANDBOX_BUSY"));
    assert!(busy.retryable);
    assert!(busy.details.is_none());

    // A machine that actually went missing is still an outage.
    let lost = failure_error(&ManagedFailure::Backend(BackendFailureKind::GuestFailure));
    assert_eq!((lost.status, lost.code), (502, "AGENT_UNAVAILABLE"));
    assert!(lost.retryable);
}
