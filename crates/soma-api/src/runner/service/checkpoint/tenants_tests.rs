//! Checkpoints two callers gave the same id, through the runner's checkpoint routes.

use std::sync::{Arc, atomic::Ordering};

use soma::{BackendKind, InstanceId, MachineName, SandboxEntry, SandboxLiveness, SandboxPhase};

use crate::runner::{
    ids::SandboxId,
    keys::tests::TENANT,
    keys::tests::TOKEN,
    service::{
        Runner, RunnerResponse,
        flow_tests::{Engine, body_of, call_as, created_id, runner},
        second_tenant::{self, OTHER_TOKEN},
    },
};

/// The id both callers choose: an `operation_id` is the caller's own, so nothing stops them.
fn backup() -> String {
    "b".repeat(32)
}

/// Creates a sandbox under `token` and captures a checkpoint of it named [`backup`].
async fn captured(runner: &Runner, token: &str) -> String {
    let created = call_as(runner, token, http::Method::POST, "/api/v1/sandboxes", "").await;
    assert_eq!(created.status, 201);
    let sandbox = created_id(&created);
    let capture = call_as(
        runner,
        token,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{sandbox}/checkpoints"),
        &format!(r#"{{"operation_id":"{}"}}"#, backup()),
    )
    .await;
    assert_eq!(capture.status, 200);
    sandbox
}

fn instance_of(sandbox: &str) -> String {
    let id = SandboxId::parse(sandbox).expect("a sandbox id");
    id.instance_id().expect("an instance").as_str().to_owned()
}

async fn delete(runner: &Runner, token: &str, path: &str) -> RunnerResponse {
    call_as(runner, token, http::Method::DELETE, path, "").await
}

/// Two tenants each capture a checkpoint named alike. Indexed by that name alone, the second
/// capture replaced the first tenant's entry, and the first tenant's delete was answered `404`
/// from the second tenant's entry before its own checkpoint was ever looked for.
#[tokio::test]
async fn tenants_that_name_a_checkpoint_alike_each_keep_their_own() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    second_tenant::admit(&runner, 4);
    let mine = captured(&runner, TOKEN).await;
    let theirs = captured(&runner, OTHER_TOKEN).await;
    let by_name = format!("/api/v1/checkpoints/{}", backup());

    let deleted = delete(&runner, TOKEN, &by_name).await;
    assert_eq!(
        deleted.status,
        200,
        "{}",
        String::from_utf8_lossy(&deleted.body)
    );
    assert_eq!(
        body_of(&deleted)["result"]["instance_id"],
        instance_of(&mine),
        "the first tenant removed its own checkpoint"
    );
    let left: Vec<String> = engine
        .checkpoints
        .lock()
        .expect("checkpoints")
        .keys()
        .cloned()
        .collect();
    assert_eq!(left, [format!("{}/{}", instance_of(&theirs), backup())]);

    // Its entry is gone, and the other tenant's is not its to find.
    assert_eq!(delete(&runner, TOKEN, &by_name).await.status, 404);
    assert_eq!(delete(&runner, OTHER_TOKEN, &by_name).await.status, 200);
    assert!(engine.checkpoints.lock().expect("checkpoints").is_empty());
}

/// One tenant gives two of its sandboxes' checkpoints the same id. The id alone then names
/// neither, and the route that names the sandbox removes exactly that one.
#[tokio::test]
async fn a_name_one_tenant_used_twice_needs_its_sandbox() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let first = captured(&runner, TOKEN).await;
    let second = captured(&runner, TOKEN).await;

    let by_name = format!("/api/v1/checkpoints/{}", backup());
    assert_eq!(delete(&runner, TOKEN, &by_name).await.status, 404);
    assert_eq!(engine.checkpoints.lock().expect("checkpoints").len(), 2);

    let of_first = format!("/api/v1/sandboxes/{first}/checkpoints/{}", backup());
    assert_eq!(delete(&runner, TOKEN, &of_first).await.status, 200);
    let left: Vec<String> = engine
        .checkpoints
        .lock()
        .expect("checkpoints")
        .keys()
        .cloned()
        .collect();
    assert_eq!(left, [format!("{}/{}", instance_of(&second), backup())]);
    // With one left, the name is enough again.
    assert_eq!(delete(&runner, TOKEN, &by_name).await.status, 200);
}

/// A delete by id used to be answered from the index before its body was read. With one of two
/// checkpoints of the same id gone, a retry that named that one's sandbox removed the other.
#[tokio::test]
async fn a_delete_by_id_is_held_to_the_sandbox_and_digest_its_body_names() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let runner = runner(&engine, r#""*""#, "null");
    let first = captured(&runner, TOKEN).await;
    let second = captured(&runner, TOKEN).await;
    let by_name = format!("/api/v1/checkpoints/{}", backup());
    let under_first = format!("/api/v1/sandboxes/{first}/checkpoints/{}", backup());
    let digest = |pair: &str| format!("sha256:{}", pair.repeat(32));
    let naming = |sandbox: &str, digest: &str| {
        format!(r#"{{"sandbox_id":"{sandbox}","state_digest":"{digest}"}}"#)
    };
    let send = |path: String, body: String| {
        let runner = &runner;
        async move { call_as(runner, TOKEN, http::Method::DELETE, &path, &body).await }
    };
    let held = || engine.checkpoints.lock().expect("checkpoints").len();

    // The id names two; the body says which, and the digest in the index is the default.
    let deleted = send(by_name.clone(), format!(r#"{{"sandbox_id":"{second}"}}"#)).await;
    assert_eq!(deleted.status, 200, "{:?}", body_of(&deleted));
    assert_eq!(held(), 1);

    // The one left is the first's, and nothing that names something else may remove it.
    for (path, body, status) in [
        (&by_name, naming(&second, &digest("22")), 404),
        (
            &by_name,
            naming(SandboxId::mint('b').as_str(), &digest("22")),
            421,
        ),
        (&by_name, naming(&first, &digest("99")), 409),
        (
            &by_name,
            format!(r#"{{"state_digest":"{}"}}"#, digest("99")),
            409,
        ),
        (&by_name, format!(r#"{{"sandbox":"{second}"}}"#), 400),
        (&under_first, naming(&second, &digest("22")), 400),
        (&under_first, naming(&first, &digest("99")), 409),
    ] {
        let refused = send(path.clone(), body.clone()).await;
        assert_eq!(
            refused.status,
            status,
            "{path} {body}: {:?}",
            body_of(&refused)
        );
        assert_eq!(held(), 1, "{path} {body}");
    }

    let deleted = send(by_name, naming(&first, &digest("22"))).await;
    assert_eq!(deleted.status, 200, "{:?}", body_of(&deleted));
    assert_eq!(held(), 0);
}

/// Nothing can be restored or forked over a suspension, so the owner asked for those was none, and
/// its tenant could not name the checkpoints the ended sandbox still held.
#[tokio::test]
async fn a_suspended_sandboxs_checkpoint_is_its_own_tenants_to_delete() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let sandbox = captured(&runner(&engine, r#""*""#, "null"), TOKEN).await;
    engine
        .suspended
        .lock()
        .expect("suspended")
        .push(SandboxEntry::new(
            InstanceId::new(instance_of(&sandbox)).expect("instance"),
            SandboxPhase::Terminating,
            BackendKind::LinuxKvm,
            Some(MachineName::parse(format!("t-{TENANT}")).expect("label")),
            SandboxLiveness::Absent,
        ));

    let restarted = runner(&engine, r#""*""#, "null");
    second_tenant::admit(&restarted, 4);
    let path = format!("/api/v1/checkpoints/{}", backup());
    let body = format!(
        r#"{{"sandbox_id":"{sandbox}","state_digest":"sha256:{}"}}"#,
        "22".repeat(32)
    );
    for (token, status) in [(OTHER_TOKEN, 404), (TOKEN, 200)] {
        let answered = call_as(&restarted, token, http::Method::DELETE, &path, &body).await;
        assert_eq!(answered.status, status, "{:?}", body_of(&answered));
    }
}

/// A reboot of the host clears every sandbox's record and leaves the checkpoints. A delete that
/// names all of one was then told `404`, and its files stayed on the host.
#[tokio::test]
async fn after_a_reboot_a_checkpoint_is_still_its_own_tenants_to_delete() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let sandbox = captured(&runner(&engine, r#""*""#, "null"), TOKEN).await;

    let rebooted = runner(&engine, r#""*""#, "null");
    second_tenant::admit(&rebooted, 4);
    let path = format!("/api/v1/checkpoints/{}", backup());
    let body = format!(
        r#"{{"sandbox_id":"{sandbox}","state_digest":"sha256:{}"}}"#,
        "22".repeat(32)
    );
    for (token, status) in [(OTHER_TOKEN, 404), (TOKEN, 200)] {
        let answered = call_as(&rebooted, token, http::Method::DELETE, &path, &body).await;
        assert_eq!(answered.status, status, "{:?}", body_of(&answered));
    }
}
