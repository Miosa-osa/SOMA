//! What one tenant's slow endings cost the others, and its own sandboxes.

use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use super::{
    super::{
        flow_tests::{Engine, call, call_as, runner},
        second_tenant::{self, OTHER_TOKEN},
    },
    id_of,
};
use crate::runner::{ids::SandboxId, keys::tests::TOKEN};

/// Machines whose hosts do not answer until this is dropped, so a test that fails still ends.
struct Silence<'a>(&'a Engine);

impl Drop for Silence<'_> {
    fn drop(&mut self) {
        self.0.egress_hosts.lock().expect("hosts").silent.clear();
    }
}

fn instance(id: &str) -> String {
    let instance = SandboxId::parse(id).expect("id").instance_id();
    instance.expect("instance").as_str().to_owned()
}

#[tokio::test]
async fn a_tenants_slow_endings_hold_neither_another_tenants_nor_its_own_idle_sandboxes() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    second_tenant::admit(&runner, 4);
    let created = |token, body| {
        let runner = &runner;
        async move {
            id_of(&call_as(runner, token, http::Method::POST, "/api/v1/sandboxes", body).await)
        }
    };
    let slow = [
        created(TOKEN, r#"{"timeout_sec":1}"#).await,
        created(TOKEN, r#"{"timeout_sec":1}"#).await,
    ];
    let silence = Silence(&engine);
    engine.egress_hosts.lock().expect("hosts").silent =
        slow.iter().map(|id| instance(id)).collect();
    let asked = |id: &str| {
        let hosts = engine.egress_hosts.lock().expect("hosts");
        hosts.asked.contains(&instance(id))
    };
    let until = async |what: &str, met: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !met() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let checks = async {
        until("both slow sandboxes to be asked to end", &|| {
            slow.iter().all(|id| asked(id))
        })
        .await;
        // These run out while the pass waits for the slow ones.
        let other = created(OTHER_TOKEN, r#"{"timeout_sec":1}"#).await;
        let idle = created(TOKEN, r#"{"timeout_sec":0,"idle_timeout_sec":1}"#).await;
        until("the other tenant's sandbox to end", &|| asked(&other)).await;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        // It has no place to be ended in, so it is still its tenant's to use.
        assert!(!asked(&idle));
        let path = format!("/api/v1/sandboxes/{idle}/exec");
        let used = call(&runner, http::Method::POST, &path, r#"{"command":"true"}"#).await;
        assert_eq!(used.status, 200);
        drop(silence);
    };
    tokio::join!(runner.reap(), checks);

    assert_eq!(engine.destroys.load(Ordering::SeqCst), 3);
    assert_eq!(runner.sandboxes().live(), 1, "the one that was used again");
}
