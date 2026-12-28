//! What a recovery records of a sandbox by what its host answered the deny.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use soma_local::EgressSetFailure;

use super::{
    body_of, network, open, runner, script,
    sweep::{lapsed, until},
    swept,
};
use crate::runner::{
    ids::SandboxId,
    keys::tests::{TENANT, TOKEN},
    service::{
        Runner,
        flow_tests::{Engine, pooled_runner},
        scope_tests::labelled,
    },
};

/// A restarted runner whose one sandbox answered the recovery's deny with `failure`.
async fn recovered(engine: &Arc<Engine>, failure: EgressSetFailure) -> (Runner, String) {
    let id = SandboxId::mint('3');
    engine
        .listed
        .lock()
        .expect("listed")
        .push(labelled(&id, TENANT));
    script(engine, vec![Err(failure)]);
    let runner = runner(engine, r#""*""#, "null");
    assert!(runner.recover_sandboxes().await);
    (runner, id.to_string())
}

/// A host that could not be asked has said nothing of its sandbox. It used to be left
/// unrecorded, so every later open was refused `egress_not_windowed`, which is not retryable
/// and was not true.
#[tokio::test]
async fn a_sandbox_whose_host_could_not_be_asked_can_still_be_opened() {
    for failure in [EgressSetFailure::Unavailable, EgressSetFailure::NotActive] {
        let engine = Arc::new(Engine::default());
        let (runner, id) = recovered(&engine, failure).await;
        let unknown = network(&runner, &id).await;
        assert!(unknown["base"].is_null(), "nothing is claimed of it");

        let opened = open(&runner, &id, "w1", 60_000).await;

        assert_eq!(opened.status, 200, "{:?}", body_of(&opened));
        let known = network(&runner, &id).await;
        assert_eq!(known["base"]["windowed"], true);
        assert_eq!(known["current"]["egress"], "internet");
    }
}

/// The host's own word is what makes a sandbox one that holds no window, whether it is given
/// at the recovery or at the first open after it, and nothing is then owed a deny.
#[tokio::test]
async fn a_sandbox_whose_host_says_it_is_not_windowed_is_refused_and_owed_nothing() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = recovered(&engine, EgressSetFailure::Unavailable).await;
    // The open asks for the deny that is still owed first, and that answer is all it needs.
    script(&engine, vec![Err(EgressSetFailure::NotWindowed)]);

    for asked in [2, 2] {
        let refused = open(&runner, &id, "w1", 60_000).await;
        assert_eq!(refused.status, 409);
        assert_eq!(body_of(&refused)["error"]["code"], "egress_not_windowed");
        swept(&runner).await;
        assert_eq!(super::calls(&engine).len(), asked, "asked once, not swept");
    }

    let engine = Arc::new(Engine::default());
    let (runner, id) = recovered(&engine, EgressSetFailure::NotWindowed).await;
    assert_eq!(open(&runner, &id, "w1", 60_000).await.status, 409);
    assert_eq!(
        super::calls(&engine).len(),
        1,
        "the host is not asked again"
    );
}

/// The timers died with the process before, and the recovery used to ask once and only log a
/// failure, so the window stayed open until the machine host's own fifteen minutes were over.
#[tokio::test]
async fn a_recovered_sandbox_that_did_not_confirm_its_deny_is_asked_again_until_it_does() {
    for failure in [
        EgressSetFailure::Unavailable,
        EgressSetFailure::NotActive,
        EgressSetFailure::FlipFailed,
    ] {
        let engine = Arc::new(Engine::default());
        let (runner, id) = recovered(&engine, failure).await;
        let owed = network(&runner, &id).await;
        assert!(owed["current"].is_null(), "{owed}");
        assert!(owed["window_id"].is_null(), "{owed}");

        script(&engine, vec![Err(failure)]);
        swept(&runner).await;
        assert_eq!(super::calls(&engine).len(), 2, "asked again");
        swept(&runner).await;
        assert_eq!(super::calls(&engine).len(), 3, "and until it confirms");
        swept(&runner).await;
        assert_eq!(super::calls(&engine).len(), 3, "and not after");
        let denied = network(&runner, &id).await;
        assert_eq!(denied["current"]["egress"], "denied");
    }
}

/// A recovery that runs while the runner serves adopts every sandbox before it has asked any
/// host. The sandboxes behind a host that did not answer were unrecorded until it did, and an
/// open on one was refused `egress_not_windowed` though it was windowed.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_behind_a_silent_host_is_answered_and_not_shut_by_the_recovery() {
    let engine = Arc::new(Engine::default());
    let ids = [SandboxId::mint('3'), SandboxId::mint('3')];
    let hosts = ids
        .each_ref()
        .map(|id| id.instance_id().expect("instance").as_str().to_owned());
    engine
        .listed
        .lock()
        .expect("listed")
        .extend(ids.each_ref().map(|id| labelled(id, TENANT)));
    engine.egress_hosts.lock().expect("hosts").silent = [hosts[0].clone()].into();
    let asked = || engine.egress_hosts.lock().expect("hosts").asked.clone();
    // Too few facades to ask the second host beside the first, so the open comes before its turn.
    let runner = Arc::new(pooled_runner(&engine, 4));

    let recovering = {
        let runner = Arc::clone(&runner);
        tokio::spawn(async move { runner.recover_sandboxes().await })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while asked().is_empty() {
        assert!(Instant::now() < deadline, "the first host was never asked");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let opened = open(&runner, ids[1].as_str(), "w1", 60_000).await;
    engine.egress_hosts.lock().expect("hosts").silent.clear();
    assert!(recovering.await.expect("the recovery ends"));

    assert_eq!(opened.status, 200, "{:?}", body_of(&opened));
    // The window is this process's own, so the recovery that came to it later left it open.
    assert_eq!(asked(), hosts);
    let known = network(&runner, ids[1].as_str()).await;
    assert_eq!(known["window_id"], "w1");
    // The first was denied, and is windowed by its host's own answer.
    let known = network(&runner, ids[0].as_str()).await;
    assert_eq!(known["base"]["windowed"], true);
}

/// Lets every host answer when the test ends, so a failed assertion is not waited out behind one.
struct Released<'a>(&'a Engine);

impl Drop for Released<'_> {
    fn drop(&mut self) {
        self.0.egress_hosts.lock().expect("hosts").silent.clear();
    }
}

/// The public sockets open once the recovery returns. It used to ask one host after the other and
/// wait for each answer, so a few hosts busy with long commands kept a restarted runner from
/// serving for as long as all of their waits together.
#[tokio::test]
async fn a_recovery_stops_waiting_for_silent_hosts_and_asks_the_rest_while_it_serves() {
    let engine = Arc::new(Engine::default());
    let ids: Vec<SandboxId> = (0..3).map(|_| SandboxId::mint('3')).collect();
    let names = ids
        .iter()
        .map(|id| id.instance_id().expect("instance").as_str().to_owned());
    let listed = ids.iter().map(|id| labelled(id, TENANT));
    engine.listed.lock().expect("listed").extend(listed);
    engine.egress_hosts.lock().expect("hosts").silent = names.collect();
    let _released = Released(&engine);
    let asked = || engine.egress_hosts.lock().expect("hosts").asked.len();
    let runner = Arc::new(pooled_runner(&engine, 4));
    let recovering = {
        let runner = Arc::clone(&runner);
        tokio::spawn(async move { runner.recover_sandboxes().await })
    };
    // Real time: only the recovery's own wait is on the clock paused below.
    let until = async |what: &str, reached: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !reached() {
            assert!(Instant::now() < deadline, "{what}");
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    until("the first host was never asked", &|| asked() == 1).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    until("the recovery waits on", &|| recovering.is_finished()).await;
    assert_eq!(asked(), 1, "every host was still silent");
    assert!(recovering.await.expect("the recovery ends"));

    engine.egress_hosts.lock().expect("hosts").silent.clear();
    until("the rest were never asked", &|| {
        ids.iter().all(|id| runner.windows.base(id).is_some())
    })
    .await;
    assert_eq!(asked(), 3, "each once");
}

/// The place a recovered host gives back goes to the windows that have run out, and so does the
/// one a failed close gives back. Both used to go to the next recovered host, so on a pool with
/// one closer a window stayed open until every silent host of the backlog had given up.
#[tokio::test]
async fn a_window_that_ran_out_is_closed_before_the_next_recovered_host_is_asked() {
    let engine = Arc::new(Engine::default());
    let ids = [SandboxId::mint('3'), SandboxId::mint('3')];
    let backlog = ids
        .each_ref()
        .map(|id| id.instance_id().expect("instance").as_str().to_owned());
    let listed = ids.each_ref().map(|id| labelled(id, TENANT));
    engine.listed.lock().expect("listed").extend(listed);
    engine.egress_hosts.lock().expect("hosts").silent = backlog.clone().into();
    let _released = Released(&engine);
    let asked = || engine.egress_hosts.lock().expect("hosts").asked.clone();
    let runner = Arc::new(pooled_runner(&engine, 4));
    let recovering = {
        let runner = Arc::clone(&runner);
        tokio::spawn(async move { runner.recover_sandboxes().await })
    };
    until("the first host to be asked", || asked().len() == 1).await;
    for _ in 0..2 {
        lapsed(&runner, TOKEN).await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    let before = asked().len();
    // The recovered host confirms, and the first close after it does not.
    let denied = Ok(soma_local::EgressSetOutcome {
        open: false,
        dns: false,
        changed: true,
    });
    script(&engine, vec![denied, Err(EgressSetFailure::Unavailable)]);

    engine
        .egress_hosts
        .lock()
        .expect("hosts")
        .silent
        .remove(&backlog[0]);
    until("the second host to be asked", || {
        asked().last() == Some(&backlog[1])
    })
    .await;

    let order = asked()[before..].to_vec();
    assert_eq!(order.len(), 4, "two windows, one retry, then the backlog");
    assert_ne!(order[0], order[1], "a failed close does not retry itself");
    assert_eq!(order[2], order[0]);
    assert!(runner.windows.expired(Instant::now()).is_empty());
    engine.egress_hosts.lock().expect("hosts").silent.clear();
    assert!(recovering.await.expect("the recovery ends"));
}
