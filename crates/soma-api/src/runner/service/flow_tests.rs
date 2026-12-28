//! Request flows through the runner with a fake facade: recovery, expiry, and tenant scope.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
use soma::{
    BackendFailureKind, DestroyMachineRequest, ExecuteMachineRequest, FileMachineRequest,
    InspectMachineRequest, LaunchMachineRequest, ManagedFailure, PtyMachineRequest, SandboxEntry,
    StopMachineRequest, TerminalStatus,
};

use super::{Runner, RunnerRequest, RunnerResponse};
use crate::{
    envelope::ApiError,
    facade::{
        CommandOutcome, FileOutcome, LifecycleOutcome, SandboxFacade, SandboxSnapshot,
        TerminalOutcome,
    },
    runner::{
        backend::Backend,
        config::{RunnerConfig, tests::document},
        journal::{
            Journal,
            tests::{scratch, wait_for},
        },
        keys::tests::{TENANT, TOKEN, event, hash_of},
    },
};

mod checkpoint_fake;
mod egress_fake;
mod fake;
mod read;
mod recovered;
pub(super) use egress_fake::EgressHosts;
pub(super) use fake::StreamScript;
pub(super) use read::{body_of, created_id, reap_until_destroyed, swept, timing_of};

const RECEIPT: &str = include_str!("../../../tests/fixtures/receipt.json");

#[derive(Default)]
pub(super) struct Engine {
    /// How many launches reached the facade.
    pub(super) launches: AtomicUsize,
    pub(super) launched: Mutex<Vec<LaunchMachineRequest>>,
    pub(super) destroys: AtomicUsize,
    /// How many destroys still give up waiting for the sandbox before one goes through.
    pub(super) destroys_held: AtomicUsize,
    /// How many commands reached the facade. A refused command must leave this where it was.
    pub(super) execs: AtomicUsize,
    /// A refusal the next command gets instead of running, so a test can drive the failure paths
    /// the engine reports after it has taken an operation.
    pub(super) exec_refusal: Mutex<Option<BackendFailureKind>>,
    pub(super) listed: Mutex<Vec<SandboxEntry>>,
    /// Suspended sandboxes: only the owner of their checkpoints is still answered for.
    pub(super) suspended: Mutex<Vec<SandboxEntry>>,
    /// Whoever is ending a listed sandbox is alive and holds its turn.
    pub(super) ending_elsewhere: std::sync::atomic::AtomicBool,
    /// Makes every listing fail, as a store that cannot be read does.
    pub(super) unlistable: std::sync::atomic::AtomicBool,
    pub(super) restore_names: Mutex<Vec<Option<soma::MachineName>>>,
    /// The request of every restore that reached the facade, in order.
    pub(super) restored: Mutex<Vec<LaunchMachineRequest>>,
    /// How long each command takes, for tests of commands that outlast the idle timeout.
    pub(super) exec_delay: Mutex<Duration>,
    /// How long each guest file operation takes, as one waiting for its sandbox's turn would.
    pub(super) file_delay: Mutex<Duration>,
    /// How long the machine's host takes to answer a pause, a resume, a checkpoint, an
    /// inspection or an egress change, as one that is busy with a command would.
    pub(super) host_delay: Mutex<Duration>,
    /// How long each terminal call takes, as a long `read` with `wait_ms` would.
    pub(super) terminal_delay: Mutex<Duration>,
    /// Makes every terminal open and silent: a read waits as long as it asked to, as it would
    /// inside the guest, and then answers that nothing was written.
    pub(super) terminal_silent: std::sync::atomic::AtomicBool,
    /// Output a streaming command delivers one chunk at a time, with the command held open
    /// after the first chunk until the gate is released. Taken by the next streaming command.
    pub(super) stream_script: Mutex<Option<StreamScript>>,
    /// A launch holds here until the test releases it, so a create's answer can be observed while
    /// the launch it started is still in flight.
    pub(super) launch_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// The failure the next launch, restore or fork ends with, taken one at a time.
    pub(super) launch_refusal: Mutex<Option<ManagedFailure>>,
    /// What the next command reports as its terminal status, taken one at a time.
    pub(super) exec_status: Mutex<Option<TerminalStatus>>,
    /// Every egress change that reached the facade, in order.
    pub(super) egress_calls: Mutex<Vec<soma_local::EgressSetRequest>>,
    /// What the next egress changes answer instead of succeeding, taken one at a time.
    pub(super) egress_script: Mutex<
        std::collections::VecDeque<
            Result<soma_local::EgressSetOutcome, soma_local::EgressSetFailure>,
        >,
    >,
    /// Which sandboxes' hosts do not answer an egress change yet, and which were asked.
    pub(super) egress_hosts: Mutex<EgressHosts>,
    /// What the next capture is refused with instead of publishing, taken one at a time.
    pub(super) checkpoint_refusal: Mutex<Option<soma_local::CheckpointFailure>>,
    /// The guest every file call reaches.
    pub(super) guest: Mutex<crate::runner::files::tests::MemoryGuest>,
    /// Enables in-place pause/resume simulation on the fake facade.
    pub(super) pause_enabled: std::sync::atomic::AtomicBool,
    pub(super) paused_instances: Mutex<std::collections::HashSet<String>>,
    /// Enables checkpoint/fork/discard simulation on the fake facade.
    pub(super) checkpoint_enabled: std::sync::atomic::AtomicBool,
    pub(super) checkpoints: Mutex<std::collections::HashMap<String, soma_local::CheckpointReceipt>>,
    pub(super) checkpoint_tenants: Mutex<std::collections::HashMap<soma::InstanceId, String>>,
    /// Makes the facade one that captures and discards but leaves the listing as the trait
    /// gives it, as a facade written before the listing existed does.
    pub(super) checkpoints_unlisted: std::sync::atomic::AtomicBool,
    pub(super) forks: AtomicUsize,
    /// The request of every fork that reached the facade, in order.
    pub(super) forked: Mutex<Vec<LaunchMachineRequest>>,
    /// The shape the durable record of any sandbox holds, as its launch wrote it.
    pub(super) recorded_shape: Mutex<Option<soma::MachineShape>>,
}

struct Fake(Arc<Engine>);

/// A runner whose table holds `TOKEN` for `TENANT` with the given scope and cap.
pub(super) fn runner(engine: &Arc<Engine>, projects: &str, max_concurrent: &str) -> Runner {
    runner_on(backend(engine, || {}), projects, max_concurrent)
}

/// A runner that does `opening` each time a call of it is given a facade.
pub(super) fn runner_opening(
    engine: &Arc<Engine>,
    max_concurrent: &str,
    opening: impl Fn() + Send + Sync + 'static,
) -> Runner {
    runner_on(backend(engine, opening), r#""*""#, max_concurrent)
}

fn backend(engine: &Arc<Engine>, opening: impl Fn() + Send + Sync + 'static) -> Backend {
    let engine = Arc::clone(engine);
    Backend::new(Arc::new(move || {
        opening();
        Ok(Box::new(Fake(Arc::clone(&engine))) as Box<dyn SandboxFacade>)
    }))
}

/// A runner leasing from a real pool of `workers` facades, sharing the bounds the service gives
/// a pool that size with its loopback listener, as the service starts its own runner.
pub(super) fn pooled_runner(engine: &Arc<Engine>, workers: usize) -> Runner {
    let pool = crate::pool::FacadePool::open(workers, || Ok::<_, ()>(Fake(Arc::clone(engine))))
        .expect("open the pool");
    let opener = move || {
        let lease = pool.acquire_timeout(Duration::from_millis(200));
        lease
            .map(|lease| Box::new(lease) as Box<dyn SandboxFacade>)
            .ok_or_else(|| ApiError::new(503, "runtime_busy", "no facade is free", true))
    };
    let creates = std::num::NonZeroUsize::new(workers).expect("a pool has a worker");
    let admission = crate::CreateAdmission::new(creates).with_workers(workers);
    let backend = Backend::new(Arc::new(opener)).sharing(&admission);
    runner_on(backend, r#""*""#, "null")
}

fn runner_on(backend: Backend, projects: &str, max_concurrent: &str) -> Runner {
    let config =
        RunnerConfig::parse(&serde_json::to_vec(&document()).expect("encode")).expect("config");
    let journal = Journal::open(&scratch("flow"), "miosa-host-03").expect("journal");
    let runner = Runner::new(Arc::new(config), backend, journal);
    let now = Instant::now();
    for line in [
        r#"{"seq":0,"kind":"snapshot_begin"}"#.to_owned(),
        format!(
            r#"{{"seq":1,"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":{projects},"rate_per_s":null}}"#,
            hash_of(TOKEN)
        ),
        format!(
            r#"{{"seq":2,"kind":"tenant_policy","tenant_id":"{TENANT}","soma":true,"suspended":false,"max_concurrent_share":{max_concurrent}}}"#
        ),
        r#"{"seq":3,"kind":"snapshot_end"}"#.to_owned(),
    ] {
        runner.keys().apply(&event(&line), now).expect("applies");
    }
    runner
}

pub(super) async fn call(
    runner: &Runner,
    method: http::Method,
    path: &str,
    body: &str,
) -> RunnerResponse {
    call_as(runner, TOKEN, method, path, body).await
}

pub(super) async fn call_as(
    runner: &Runner,
    token: &str,
    method: http::Method,
    path: &str,
    body: &str,
) -> RunnerResponse {
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(path, query)| (path, Some(query.to_owned())));
    runner
        .handle(RunnerRequest {
            method,
            path: path.to_owned(),
            query,
            authorization: Some(format!("Bearer {token}")),
            body: Bytes::from(body.to_owned()),
            received: Instant::now(),
            forwarded: false,
            upgrade: false,
            content_type: None,
            streamed: None,
        })
        .await
}

#[tokio::test]
async fn an_expired_sandbox_is_destroyed_by_the_reaper() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    // A sandbox with time left is not swept. Its timeout is an hour rather than a second because
    // this is about the sweep's own rule, not about how fast one request follows another: the one
    // meant to expire is created below.
    let living = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        r#"{"timeout_sec":3600}"#,
    )
    .await;
    assert_eq!(living.status, 201);
    runner.reap().await;
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 0);
    assert_eq!(runner.sandboxes().live(), 1);

    // One whose time is up is swept, and the sweep journals its expiry.
    let created = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        r#"{"timeout_sec":1}"#,
    )
    .await;
    assert_eq!(created.status, 201);

    reap_until_destroyed(&runner, &engine).await;

    assert_eq!(engine.destroys.load(Ordering::SeqCst), 1);
    assert_eq!(
        runner.sandboxes().live(),
        1,
        "only the sandbox whose time was up is swept"
    );
    // The create's own paperwork is the transport's job; the sweep journals its expiry.
    wait_for(runner.journal(), 1);
    let journal = std::fs::read_to_string(runner.journal().path()).expect("journal");
    let line: serde_json::Value =
        serde_json::from_str(journal.lines().next().expect("a line")).expect("JSON");
    assert_eq!(line["kind"], "expire");
    assert_eq!(line["reason"], "timeout");
    assert_eq!(line["key_id"], "k-1");
    let gone = call(
        &runner,
        http::Method::DELETE,
        &format!("/api/v1/sandboxes/{}", created_id(&created)),
        "",
    )
    .await;
    assert_eq!(gone.status, 200, "a reaped sandbox reads as destroyed");
}

#[tokio::test]
async fn tenant_cap_and_project_scope_are_enforced_before_the_facade() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#"["11111111-1111-4111-8111-111111111111"]"#, "1");

    let other_project = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        r#"{"project_id":"22222222-2222-4222-8222-222222222222"}"#,
    )
    .await;
    assert_eq!(other_project.status, 403);
    assert_eq!(other_project.body, br#"{"error":"forbidden"}"#.to_vec());

    let first = call(
        &runner,
        http::Method::POST,
        "/api/v1/sandboxes",
        r#"{"project_id":"11111111-1111-4111-8111-111111111111"}"#,
    )
    .await;
    assert_eq!(first.status, 201);
    let second = call(&runner, http::Method::POST, "/api/v1/sandboxes", "").await;
    assert_eq!(second.status, 429);
}
