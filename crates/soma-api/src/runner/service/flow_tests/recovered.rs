//! What a restarted runner has back once it has recovered: its tenants' sandboxes, and the
//! checkpoints those sandboxes published.

use std::sync::{Arc, atomic::Ordering};

use soma::{BackendKind, MachineName, OperationId, SandboxEntry, SandboxLiveness, SandboxPhase};

use super::{Engine, TENANT, body_of, call, created_id, runner};
use crate::runner::ids::SandboxId;

/// Lists `id` on the host as a sandbox `TENANT` created, as the state store does after a restart.
pub(in crate::runner::service) fn list_on_host(engine: &Engine, id: &SandboxId) {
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
    // A fork is recorded in its source's project, which only the recovery can tell for a source of
    // the earlier run, so every fork of one waits, whether or not it states an operation.
    let operation = "c".repeat(32);
    let named = format!(r#"{{"operation_id":"{operation}","checkpoint_id":"{operation}"}}"#);
    let unnamed = format!(r#"{{"checkpoint_id":"{operation}"}}"#);
    let path = format!("/api/v1/sandboxes/{live}/fork");
    for body in [&named, &unnamed] {
        let early = call(&runner, http::Method::POST, &path, body).await;
        assert_eq!(early.status, 429, "{:?}", body_of(&early));
    }
    // The source of this run is known. A fork of it sent again names the sandbox its first
    // attempt left, so that waits as well.
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    let source = SandboxId::parse(&created_id(&created)).expect("id");
    list_on_host(&engine, &source);
    let forked = source.fork(TENANT, &OperationId::new(&operation).expect("operation"));
    list_on_host(&engine, &forked);
    std::fs::write(entry(&forked), b"{}").expect("an entry of the earlier run");
    let path = format!("/api/v1/sandboxes/{source}/fork");
    let early = call(&runner, http::Method::POST, &path, &named).await;
    assert_eq!(early.status, 429, "{:?}", body_of(&early));
    assert!(entry(&forked).exists());
    // One that states no operation repeats nothing, so it reaches the engine, which here
    // cannot fork.
    let first = call(&runner, http::Method::POST, &path, &unnamed).await;
    assert_eq!(first.status, 501, "{:?}", body_of(&first));

    engine.unlistable.store(false, Ordering::SeqCst);
    while runner.sandboxes().awaits_recovery(&ending) {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(runner.sandboxes().live(), 4, "all of them were adopted");
    // The one still ending is only ever destroyed, and a refused restore of it is not its end.
    assert_eq!(restore(&ending).await.status, 404);
    assert!(entry(&ending).exists());
}

/// A key scoped to the source's project was told `404` for a fork during the recovery, which it
/// does not send again; a fork that was served then was recorded in no project for its whole life.
#[tokio::test(start_paused = true)]
async fn a_scoped_keys_fork_waits_for_the_recovery_and_is_then_in_its_sources_project() {
    const PROJECT: &str = "22222222-2222-4222-8222-222222222222";
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let first = runner(&engine, r#""*""#, "null");
    let body = format!(r#"{{"project_id":"{PROJECT}"}}"#);
    let created = call(&first, http::Method::POST, "/api/v1/sandboxes", &body).await;
    let source = SandboxId::parse(&created_id(&created)).expect("id");
    let sandbox = format!("/api/v1/sandboxes/{source}");
    let path = format!("{sandbox}/checkpoints");
    let captured = body_of(&call(&first, http::Method::POST, &path, "").await);
    let checkpoint = captured["checkpoint_id"].as_str().expect("checkpoint_id");
    list_on_host(&engine, &source);

    // The next start has the first one's ledger, and cannot list the host yet.
    let restarted = Arc::new(runner(&engine, &format!(r#"["{PROJECT}"]"#), "null"));
    let entry = |runner: &crate::runner::service::Runner| {
        let directory = runner.journal().directory().join("lifetimes");
        directory.join(format!("{source}.json"))
    };
    std::fs::copy(entry(&first), entry(&restarted)).expect("the ledger's entry");
    drop(first);
    engine.unlistable.store(true, Ordering::SeqCst);
    restarted.recover_before_serving().await;
    let path = format!("{sandbox}/fork");
    let unnamed = format!(r#"{{"checkpoint_id":"{checkpoint}"}}"#);
    let named = format!(
        r#"{{"operation_id":"{}","checkpoint_id":"{checkpoint}"}}"#,
        "c".repeat(32)
    );
    for body in [&named, &unnamed] {
        let early = call(&restarted, http::Method::POST, &path, body).await;
        assert_eq!(early.status, 429, "{:?}", body_of(&early));
    }
    assert_eq!(engine.forks.load(Ordering::SeqCst), 0);

    engine.unlistable.store(false, Ordering::SeqCst);
    while restarted.sandboxes().awaits_recovery(&source) {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let forked = call(&restarted, http::Method::POST, &path, &unnamed).await;
    assert_eq!(forked.status, 200, "{:?}", body_of(&forked));
    let path = format!("/api/v1/sandboxes/{}/exec", created_id(&forked));
    let exec = call(
        &restarted,
        http::Method::POST,
        &path,
        r#"{"command":"true"}"#,
    )
    .await;
    let journaled = exec.journal.expect("an exec is paperwork");
    assert_eq!(journaled.project_id.as_deref(), Some(PROJECT));
}

/// Only a restore and a fork waited for the recovery. Every other call was told `404`, and a
/// caller that read a destroy's as "gone" left the machine running until its lifetime ended.
#[tokio::test(start_paused = true)]
async fn no_call_is_told_a_sandbox_or_checkpoint_is_gone_before_the_recovery() {
    let engine = Arc::new(Engine::default());
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let first = runner(&engine, r#""*""#, "null");
    let created = call(&first, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    let id = created_id(&created);
    let sandbox = format!("/api/v1/sandboxes/{id}");
    let path = format!("{sandbox}/checkpoints");
    let mut captured = Vec::new();
    for _ in 0..2 {
        captured.push(body_of(&call(&first, http::Method::POST, &path, "").await));
    }
    let by_id = |index: usize| {
        let checkpoint = captured[index]["checkpoint_id"].as_str().expect("id");
        format!("/api/v1/checkpoints/{checkpoint}")
    };
    drop(first);
    list_on_host(&engine, &SandboxId::parse(&id).expect("id"));
    engine.unlistable.store(true, Ordering::SeqCst);
    let restarted = Arc::new(runner(&engine, r#""*""#, "null"));
    restarted.recover_before_serving().await;

    let command = r#"{"command":"true"}"#;
    let named = format!(r#"{{"sandbox_id":"{id}"}}"#);
    let in_sandbox = by_id(0).replace("/api/v1", &sandbox);
    for (method, path, body) in [
        (http::Method::GET, sandbox.clone(), ""),
        (http::Method::DELETE, sandbox.clone(), ""),
        (http::Method::PATCH, sandbox.clone(), r#"{"timeout":60}"#),
        (http::Method::POST, format!("{sandbox}/exec"), command),
        (
            http::Method::POST,
            format!("{sandbox}/exec/stream"),
            command,
        ),
        (http::Method::POST, format!("{sandbox}/pause"), ""),
        (http::Method::POST, format!("{sandbox}/stop"), "{}"),
        (http::Method::GET, format!("{sandbox}/network"), ""),
        (http::Method::DELETE, by_id(0), ""),
        // The index supplies the digest these leave out.
        (http::Method::DELETE, by_id(0), &named),
        (http::Method::DELETE, in_sandbox, "{}"),
    ] {
        let early = call(&restarted, method.clone(), &path, body).await;
        assert_eq!(early.status, 429, "{method} {path}: {:?}", body_of(&early));
        assert!(early.headers.contains(&("retry-after", "0".to_owned())));
    }
    // One that names all of it is decided by the store, which needs no recovery.
    let digest = captured[1]["result"]["state_digest"]
        .as_str()
        .expect("digest");
    let body = format!(r#"{{"sandbox_id":"{id}","state_digest":"{digest}"}}"#);
    let stated = call(&restarted, http::Method::DELETE, &by_id(1), &body).await;
    assert_eq!(stated.status, 200, "{:?}", body_of(&stated));

    engine.unlistable.store(false, Ordering::SeqCst);
    while restarted.sandboxes().recovering.load(Ordering::Acquire) {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    for path in [by_id(0), sandbox] {
        let deleted = call(&restarted, http::Method::DELETE, &path, "").await;
        assert_eq!(deleted.status, 200, "{path}: {:?}", body_of(&deleted));
    }
}
