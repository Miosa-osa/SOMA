//! What a recovery records of a sandbox by what its host answered the deny.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use soma_local::EgressSetFailure;

use super::{body_of, network, open, runner, script, swept};
use crate::runner::{
    ids::SandboxId,
    keys::tests::TENANT,
    service::{Runner, flow_tests::Engine, scope_tests::labelled},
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
    let not_windowed = || Err(EgressSetFailure::NotWindowed);
    script(&engine, vec![not_windowed(), not_windowed()]);

    for asked in [3, 3] {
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
    let runner = Arc::new(runner(&engine, r#""*""#, "null"));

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
