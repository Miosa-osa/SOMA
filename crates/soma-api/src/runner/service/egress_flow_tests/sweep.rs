//! The sweep's closes beside each other: a host that does not answer, and who waits for it.
//!
//! The sweep used to close one window at a time inside the reaper, waiting for each host, so
//! every window listed after a host that did not answer, every expiry and every suspension
//! waited as long as that host's control call did.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use soma_local::EgressSetFailure;

use super::{WINDOWED, open, script, swept, windowed_sandbox};
use crate::runner::{
    REAP_INTERVAL,
    ids::SandboxId,
    service::{
        Runner,
        flow_tests::{Engine, call_as, created_id, pooled_runner},
        second_tenant::{self, OTHER_TOKEN},
    },
};

fn sandbox(id: &str) -> SandboxId {
    SandboxId::parse(id).expect("a sandbox id")
}

fn instance(id: &str) -> String {
    let instance = sandbox(id).instance_id().expect("an instance");
    instance.as_str().to_owned()
}

/// One more windowed sandbox of `token`'s tenant, with a window that has already run out.
pub(super) async fn lapsed(runner: &Runner, token: &str) -> String {
    let created = call_as(
        runner,
        token,
        http::Method::POST,
        "/api/v1/sandboxes",
        WINDOWED,
    )
    .await;
    assert_eq!(created.status, 201);
    let id = created_id(&created);
    let path = format!("/api/v1/sandboxes/{id}/network/egress");
    let body = r#"{"egress":"internet","ttl_ms":1,"window_id":"w"}"#;
    let opened = call_as(runner, token, http::Method::POST, &path, body).await;
    assert_eq!(opened.status, 200);
    id
}

/// Hosts that do not answer until this is dropped, so a test that fails still ends.
struct Silence(Arc<Engine>);

impl Drop for Silence {
    fn drop(&mut self) {
        self.0.egress_hosts.lock().expect("hosts").silent.clear();
    }
}

fn silence(engine: &Arc<Engine>, ids: &[&String]) -> Silence {
    let mut hosts = engine.egress_hosts.lock().expect("hosts");
    hosts.silent = ids.iter().map(|id| instance(id)).collect();
    Silence(Arc::clone(engine))
}

/// The sandboxes whose hosts were asked anything since the first `skip` asks.
fn asked_since(engine: &Engine, skip: usize) -> Vec<String> {
    let hosts = engine.egress_hosts.lock().expect("hosts");
    let mut asked = hosts.asked[skip..].to_vec();
    asked.sort();
    asked
}

fn asked(engine: &Engine) -> usize {
    engine.egress_hosts.lock().expect("hosts").asked.len()
}

pub(super) async fn until(what: &str, mut met: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !met() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

fn closed(runner: &Runner, id: &str) -> bool {
    runner.windows.current(&sandbox(id)).is_none()
}

#[tokio::test]
async fn a_host_that_does_not_answer_delays_no_other_sandboxes_close_and_no_reaper_pass() {
    let engine = Arc::new(Engine::default());
    let (runner, stuck) = windowed_sandbox(&engine).await;
    assert_eq!(open(&runner, &stuck, "w", 1).await.status, 200);
    let other = lapsed(&runner, crate::runner::keys::tests::TOKEN).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let silent = silence(&engine, &[&stuck]);

    runner.sweep_windows();

    until("the other sandbox's window to close", || {
        closed(&runner, &other)
    })
    .await;
    assert!(runner.windows.lapsed(&sandbox(&stuck)), "still owed a deny");
    tokio::time::timeout(Duration::from_secs(2), runner.reap())
        .await
        .expect("a reaper pass does not wait for a close");

    // The host answers at last, and the close that was waiting for it shuts the window.
    drop(silent);
    swept(&runner).await;
    assert!(closed(&runner, &stuck));
}

#[tokio::test]
async fn one_tenants_silent_hosts_hold_two_closers_and_another_tenants_window_still_closes() {
    let engine = Arc::new(Engine::default());
    let (runner, first) = windowed_sandbox(&engine).await;
    assert_eq!(open(&runner, &first, "w", 1).await.status, 200);
    let token = crate::runner::keys::tests::TOKEN;
    let mine = [
        first,
        lapsed(&runner, token).await,
        lapsed(&runner, token).await,
    ];
    second_tenant::admit(&runner, 4);
    let theirs = lapsed(&runner, OTHER_TOKEN).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let silent = silence(&engine, &mine.iter().collect::<Vec<_>>());
    let before = asked(&engine);

    runner.sweep_windows();
    until("the other tenant's window to close", || {
        closed(&runner, &theirs)
    })
    .await;
    // However often the sweep comes by, the third of this tenant's windows waits for a closer.
    for _ in 0..5 {
        runner.sweep_windows();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let reached = asked_since(&engine, before);
    assert_eq!(reached.len(), 3, "two of this tenant's and the other's");
    assert_eq!(
        reached
            .iter()
            .filter(|name| **name != instance(&theirs))
            .count(),
        2
    );

    // A close that ends hands its place on, so the third does not wait for the next sweep.
    drop(silent);
    swept(&runner).await;
    assert!(mine.iter().all(|id| closed(&runner, id)));
}

/// A window whose host did not confirm waits behind the windows found due before its retry was,
/// and ahead of the ones found due later. The ones never tried used to go first whenever they
/// ran out, so on a pool with one closer a steady stream of them held a retry back for good.
#[tokio::test]
async fn a_window_the_host_did_not_confirm_waits_its_turn_and_no_longer() {
    let engine = Arc::new(Engine::default());
    // One closer, so the order the hosts are asked in is the order of the closes.
    let runner = pooled_runner(&engine, 4);
    let token = crate::runner::keys::tests::TOKEN;
    let refuse_one = || script(&engine, vec![Err(EgressSetFailure::Unavailable)]);
    let both = [lapsed(&runner, token).await, lapsed(&runner, token).await];
    tokio::time::sleep(Duration::from_millis(20)).await;
    let before = asked(&engine);
    let asks = || engine.egress_hosts.lock().expect("hosts").asked[before..].to_vec();

    // The first close that fails hands its place to the other window, and the second to nobody.
    refuse_one();
    refuse_one();
    swept(&runner).await;
    assert_eq!(asks().len(), 2, "neither was tried again at once");
    assert_ne!(
        asks()[0],
        asks()[1],
        "the other was found due before the retry"
    );

    // The retries fall due an interval after their closes ended, and these windows are found
    // due only then.
    tokio::time::sleep(REAP_INTERVAL + Duration::from_millis(50)).await;
    let fresh = [lapsed(&runner, token).await, lapsed(&runner, token).await];
    tokio::time::sleep(Duration::from_millis(20)).await;
    let before_retry = asked(&engine);
    swept(&runner).await;

    let order = engine.egress_hosts.lock().expect("hosts").asked[before_retry..].to_vec();
    assert_eq!(order.len(), 4);
    assert_eq!(
        order[..2],
        asks()[..2],
        "the retries go first, in their order"
    );
    assert!(both.iter().chain(&fresh).all(|id| closed(&runner, id)));
}

/// The closes are a share of the pool the runner was given. They used to be eight whatever its
/// size, two for a tenant, so silent hosts of two tenants held every facade of a pool of four
/// and each request on it was refused as busy for as long as the hosts stayed silent.
#[tokio::test]
async fn silent_hosts_of_two_tenants_leave_a_small_pool_its_facades_for_requests() {
    let engine = Arc::new(Engine::default());
    let runner = pooled_runner(&engine, 4);
    second_tenant::admit(&runner, 4);
    let token = crate::runner::keys::tests::TOKEN;
    let mut due = Vec::new();
    for owner in [token, token, OTHER_TOKEN, OTHER_TOKEN] {
        due.push(lapsed(&runner, owner).await);
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    let silent = silence(&engine, &due.iter().collect::<Vec<_>>());
    let before = asked(&engine);

    runner.sweep_windows();
    until("a close to reach its host", || asked(&engine) > before).await;
    for _ in 0..5 {
        runner.sweep_windows();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(asked(&engine), before + 1, "a pool of four has one closer");

    // Three facades are free, so a request that needs one is served while the close waits.
    let created = call_as(
        &runner,
        token,
        http::Method::POST,
        "/api/v1/sandboxes",
        "{}",
    )
    .await;
    assert_eq!(created.status, 201);

    drop(silent);
    swept(&runner).await;
    assert!(due.iter().all(|id| closed(&runner, id)));
}
