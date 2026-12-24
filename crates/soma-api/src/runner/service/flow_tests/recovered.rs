//! What a restarted runner has back once it has recovered: its tenants' sandboxes, and the
//! checkpoints those sandboxes published.

use std::sync::{Arc, atomic::Ordering};

use soma::{BackendKind, MachineName, OperationId, SandboxEntry, SandboxLiveness, SandboxPhase};

use super::{Engine, TENANT, body_of, call, created_id, runner};
use crate::runner::ids::SandboxId;

/// Lists `id` on the host as a sandbox `TENANT` created, as the state store does after a restart.
fn list_on_host(engine: &Engine, id: &SandboxId) {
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
}

#[tokio::test]
async fn a_restarted_runner_readopts_the_sandboxes_its_tenants_created() {
    let engine = Arc::new(Engine::default());
    let id = SandboxId::mint('3');
    list_on_host(&engine, &id);
    let runner = runner(&engine, r#""*""#, "null");
    runner.recover_sandboxes().await;

    let exec = call(
        &runner,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/exec"),
        r#"{"command":"false"}"#,
    )
    .await;
    assert_eq!(exec.status, 200);
    assert_eq!(
        exec.body,
        br#"{"data":{"exit_code":3,"stderr":"no","stdout":""}}"#.to_vec()
    );
    let journal = exec.journal.expect("an exec is paperwork");
    assert_eq!(journal.exit_code, Some(3));
}

/// The index of retained checkpoints lived only in memory, so after a restart a delete by id
/// alone answered `404` for a checkpoint the host still held. A recovery now reads back what
/// each sandbox it adopts has published.
#[tokio::test]
async fn a_restarted_runner_still_deletes_a_checkpoint_by_its_id_alone() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let first = runner(&engine, r#""*""#, "null");
    let created = call(&first, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    let id = created_id(&created);
    let captured = call(
        &first,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{id}/checkpoints"),
        "",
    )
    .await;
    assert_eq!(captured.status, 200);
    let checkpoint = body_of(&captured)["checkpoint_id"]
        .as_str()
        .expect("checkpoint_id")
        .to_owned();
    drop(first);

    list_on_host(&engine, &SandboxId::parse(&id).expect("id"));
    let restarted = runner(&engine, r#""*""#, "null");
    assert!(restarted.recover_sandboxes().await);
    let deleted = call(
        &restarted,
        http::Method::DELETE,
        &format!("/api/v1/checkpoints/{checkpoint}"),
        "",
    )
    .await;

    assert_eq!(deleted.status, 200, "{:?}", body_of(&deleted));
    assert!(engine.checkpoints.lock().expect("checkpoints").is_empty());
}

/// A runner that serves before it could list its sandboxes. A restore of one, or the repeat of
/// the fork that made it, used to record it, and its refusal then removed what the ledger held for
/// the recovery still to come.
#[tokio::test(start_paused = true)]
async fn a_restore_or_a_fork_waits_for_the_recovery_and_a_refused_one_costs_no_ledger_entry() {
    let engine = Arc::new(Engine::default());
    let (live, ending) = (SandboxId::mint('3'), SandboxId::mint('3'));
    list_on_host(&engine, &live);
    engine
        .listed
        .lock()
        .expect("listed")
        .push(SandboxEntry::new(
            ending.instance_id().expect("instance"),
            SandboxPhase::Terminating,
            BackendKind::LinuxKvm,
            Some(MachineName::parse(format!("t-{TENANT}")).expect("label")),
            SandboxLiveness::Live,
        ));
    let runner = Arc::new(runner(&engine, r#""*""#, "null"));
    let lifetimes = runner.journal().directory().join("lifetimes");
    let entry = |id: &SandboxId| lifetimes.join(format!("{id}.json"));
    for id in [&live, &ending] {
        std::fs::write(entry(id), b"{}").expect("an entry of the earlier run");
    }
    engine.unlistable.store(true, Ordering::SeqCst);
    runner.recover_before_serving().await;
    let restore = |id: &SandboxId| {
        let (runner, path) = (
            Arc::clone(&runner),
            format!("/api/v1/sandboxes/{id}/restore"),
        );
        async move { call(&runner, http::Method::POST, &path, "{}").await }
    };

    let early = restore(&live).await;
    assert_eq!(early.status, 429, "{:?}", body_of(&early));
    assert!(entry(&live).exists());
    // A fork sent again names the sandbox its first attempt left, so it waits as well.
    let operation = "c".repeat(32);
    let forked = live.fork(TENANT, &OperationId::new(&operation).expect("operation"));
    list_on_host(&engine, &forked);
    std::fs::write(entry(&forked), b"{}").expect("an entry of the earlier run");
    let path = format!("/api/v1/sandboxes/{live}/fork");
    let body = format!(r#"{{"operation_id":"{operation}","checkpoint_id":"{operation}"}}"#);
    let early = call(&runner, http::Method::POST, &path, &body).await;
    assert_eq!(early.status, 429, "{:?}", body_of(&early));
    assert!(entry(&forked).exists());
    // One that states no operation repeats nothing, so it reaches the engine, which here
    // cannot fork.
    let body = format!(r#"{{"checkpoint_id":"{operation}"}}"#);
    let first = call(&runner, http::Method::POST, &path, &body).await;
    assert_eq!(first.status, 501, "{:?}", body_of(&first));

    engine.unlistable.store(false, Ordering::SeqCst);
    while runner.sandboxes().awaits_recovery(&ending) {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(runner.sandboxes().live(), 2, "the live ones were adopted");
    // The one still ending is not adopted, and a refused restore of it is not its end.
    assert_eq!(restore(&ending).await.status, 400);
    assert!(entry(&ending).exists());
}
