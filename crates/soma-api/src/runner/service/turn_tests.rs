//! One tenant's calls against the pool the runner leases from, as the service wires it.
//!
//! The pool has eight facades, so one sandbox may hold four of them and one tenant five. Each
//! test has one tenant ask for more than its share and then looks at what is left for another.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use super::super::{
    Runner, RunnerResponse,
    flow_tests::{Engine, body_of, call, call_as, created_id, pooled_runner},
    second_tenant::{self, OTHER_TOKEN},
};

const WORKERS: usize = 8;
const PER_SANDBOX: usize = 4;
const PER_TENANT: usize = 5;
/// How long a guest call is held, as one waiting behind a long command for its turn is.
const HELD: Duration = Duration::from_millis(900);

/// A pooled runner that also knows a second tenant, and one sandbox of that tenant.
async fn runner_with_a_neighbour(engine: &Arc<Engine>) -> (Arc<Runner>, String) {
    let runner = pooled_runner(engine, WORKERS);
    second_tenant::admit(&runner, 4);
    let created = call_as(
        &runner,
        OTHER_TOKEN,
        http::Method::POST,
        "/api/v1/sandboxes",
        "",
    )
    .await;
    assert_eq!(created.status, 201);
    (Arc::new(runner), created_id(&created))
}

async fn created(runner: &Runner) -> String {
    let created = call(runner, http::Method::POST, "/api/v1/sandboxes", "").await;
    assert_eq!(created.status, 201);
    created_id(&created)
}

fn spawned(
    runner: &Arc<Runner>,
    method: http::Method,
    path: String,
    body: &'static str,
) -> tokio::task::JoinHandle<RunnerResponse> {
    let runner = Arc::clone(runner);
    tokio::spawn(async move { call(&runner, method, &path, body).await })
}

fn code(response: &RunnerResponse) -> String {
    body_of(response)["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The neighbour's command, which must be served whatever the first tenant is doing.
async fn neighbour_runs_a_command(runner: &Runner, sandbox: &str) {
    let exec = call_as(
        runner,
        OTHER_TOKEN,
        http::Method::POST,
        &format!("/api/v1/sandboxes/{sandbox}/exec"),
        r#"{"command":"true"}"#,
    )
    .await;
    assert_eq!(
        exec.status,
        200,
        "another tenant is refused: {}",
        String::from_utf8_lossy(&exec.body)
    );
}

/// A tenant sends as many file reads at one sandbox as the pool has facades, each of which
/// would wait for the sandbox's turn holding one. Before the runner counted them they held
/// every facade, and the neighbour's command was refused `runtime_busy`.
#[tokio::test(flavor = "multi_thread")]
async fn file_calls_at_one_sandbox_are_held_to_its_share_of_the_pool() {
    let engine = Arc::new(Engine::default());
    let (runner, neighbour) = runner_with_a_neighbour(&engine).await;
    let sandbox = created(&runner).await;
    *engine.file_delay.lock().expect("delay") = HELD;

    let path = format!("/api/v1/sandboxes/{sandbox}/fs/read?path=/workspace/a.txt");
    let reads: Vec<_> = (0..WORKERS)
        .map(|_| spawned(&runner, http::Method::GET, path.clone(), ""))
        .collect();
    tokio::time::sleep(HELD / 4).await;
    neighbour_runs_a_command(&runner, &neighbour).await;

    let mut refused = 0;
    for read in reads {
        let answer = read.await.expect("a read is answered");
        if answer.status == 429 {
            assert_eq!(code(&answer), "SANDBOX_BUSY");
            refused += 1;
        }
    }
    assert_eq!(refused, WORKERS - PER_SANDBOX);
}

/// A place is held by the facade call, not by the request: a caller that goes away leaves its
/// call waiting in the pool, so going away must not buy it another.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_that_goes_away_keeps_its_place_until_its_call_ends() {
    let engine = Arc::new(Engine::default());
    let (runner, _neighbour) = runner_with_a_neighbour(&engine).await;
    let sandbox = created(&runner).await;
    *engine.file_delay.lock().expect("delay") = HELD;
    let path = format!("/api/v1/sandboxes/{sandbox}/fs/read?path=/workspace/a.txt");

    let reads: Vec<_> = (0..PER_SANDBOX)
        .map(|_| spawned(&runner, http::Method::GET, path.clone(), ""))
        .collect();
    tokio::time::sleep(HELD / 4).await;
    for read in &reads {
        read.abort();
    }
    for read in reads {
        assert!(read.await.is_err(), "the request was dropped mid-call");
    }

    let during = call(&runner, http::Method::GET, &path, "").await;
    assert_eq!(during.status, 429, "the dropped calls still hold facades");
    assert_eq!(code(&during), "SANDBOX_BUSY");

    tokio::time::sleep(HELD).await;
    *engine.file_delay.lock().expect("delay") = Duration::ZERO;
    let after = call(&runner, http::Method::GET, &path, "").await;
    assert_ne!(after.status, 429, "the places come back with the leases");
}

/// Commands, each alone at its own sandbox, are held to the tenant's share, and so is a
/// forwarded terminal call, which reaches the loopback handler through the same admission.
#[tokio::test(flavor = "multi_thread")]
async fn commands_and_forwarded_calls_are_held_to_the_tenants_share_of_the_pool() {
    let engine = Arc::new(Engine::default());
    let (runner, neighbour) = runner_with_a_neighbour(&engine).await;
    let mut sandboxes = Vec::new();
    for _ in 0..=PER_TENANT {
        sandboxes.push(created(&runner).await);
    }
    let spare = sandboxes.pop().expect("one sandbox more than the share");
    *engine.exec_delay.lock().expect("delay") = HELD;

    let commands: Vec<_> = sandboxes
        .iter()
        .map(|sandbox| {
            spawned(
                &runner,
                http::Method::POST,
                format!("/api/v1/sandboxes/{sandbox}/exec"),
                r#"{"command":"sleep 1"}"#,
            )
        })
        .collect();
    tokio::time::sleep(HELD / 4).await;

    for (route, body) in [("exec", r#"{"command":"true"}"#), ("terminal/read", "{}")] {
        let path = format!("/api/v1/sandboxes/{spare}/{route}");
        let over = call(&runner, http::Method::POST, &path, body).await;
        assert_eq!(over.status, 429, "{route}");
        assert_eq!(code(&over), "TENANT_BUSY", "{route}");
    }
    assert_eq!(engine.execs.load(Ordering::SeqCst), PER_TENANT);

    *engine.exec_delay.lock().expect("delay") = Duration::ZERO;
    neighbour_runs_a_command(&runner, &neighbour).await;
    for command in commands {
        assert_eq!(command.await.expect("a command is answered").status, 200);
    }
}

/// A create that runs a command holds its facade until the command has ended. It was counted
/// among the creates only, so one tenant's held every facade and every place for a create.
#[tokio::test(flavor = "multi_thread")]
async fn creates_that_run_a_command_are_held_to_the_tenants_share_of_the_pool() {
    let engine = Arc::new(Engine::default());
    let (runner, neighbour) = runner_with_a_neighbour(&engine).await;
    let places = runner.admission.available_permits();
    *engine.exec_delay.lock().expect("delay") = HELD;

    let creates: Vec<_> = (0..WORKERS)
        .map(|_| {
            let body = r#"{"run":{"command":"sleep 1"}}"#;
            let path = "/api/v1/sandboxes".to_owned();
            spawned(&runner, http::Method::POST, path, body)
        })
        .collect();
    while engine.execs.load(Ordering::SeqCst) < PER_TENANT {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(HELD / 4).await;
    assert_eq!(runner.admission.available_permits(), places, "all are up");
    *engine.exec_delay.lock().expect("delay") = Duration::ZERO;
    neighbour_runs_a_command(&runner, &neighbour).await;

    let mut refused = 0;
    for create in creates {
        let answer = create.await.expect("a create is answered");
        if answer.status == 429 {
            assert_eq!(code(&answer), "TENANT_BUSY");
            refused += 1;
        } else {
            assert_eq!(answer.status, 201);
        }
    }
    assert_eq!(refused, WORKERS - PER_TENANT);
}

/// A pause, a checkpoint, an inspection and an egress close take no turn at the sandbox, but
/// each asks the machine's host, which answers nothing else while it runs a command. Before
/// the runner counted them, as many of them as the pool has facades held every one for as long
/// as the command ran, and the neighbour's command was refused `runtime_busy`.
#[tokio::test(flavor = "multi_thread")]
async fn calls_that_wait_for_the_machines_host_are_held_to_the_sandboxes_share() {
    let engine = Arc::new(Engine::default());
    engine.pause_enabled.store(true, Ordering::SeqCst);
    engine.checkpoint_enabled.store(true, Ordering::SeqCst);
    let (runner, neighbour) = runner_with_a_neighbour(&engine).await;
    let sandbox = created(&runner).await;
    *engine.host_delay.lock().expect("delay") = HELD;

    let at = |rest: &str| format!("/api/v1/sandboxes/{sandbox}{rest}");
    let asked: Vec<_> = (0..WORKERS / 4)
        .flat_map(|_| {
            [
                (http::Method::POST, at("/pause")),
                (http::Method::POST, at("/checkpoints")),
                (http::Method::GET, at("")),
                (http::Method::DELETE, at("/network/egress/w1")),
            ]
        })
        .map(|(method, path)| spawned(&runner, method, path, ""))
        .collect();
    tokio::time::sleep(HELD / 4).await;
    *engine.host_delay.lock().expect("delay") = Duration::ZERO;
    neighbour_runs_a_command(&runner, &neighbour).await;

    let mut refused = 0;
    for call in asked {
        let answer = call.await.expect("a call is answered");
        if answer.status == 429 {
            assert_eq!(code(&answer), "SANDBOX_BUSY");
            refused += 1;
        }
    }
    assert_eq!(
        refused,
        WORKERS - PER_SANDBOX,
        "every such route is counted"
    );
}
