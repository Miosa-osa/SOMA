//! A window whose time has passed and that no sweep has shut yet.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use soma_local::EgressSetOutcome;

use super::{calls, open, script, windowed_sandbox};
use crate::runner::{ids::SandboxId, service::flow_tests::Engine};

const OPEN: (bool, bool) = (true, true);
const DENY: (bool, bool) = (false, false);

/// The same open repeated after the window ran out was answered `200` from the record, with an
/// expiry already in the past and without the host being asked anything. It is now denied
/// first and opened anew, so the `200` is for a window the host put in force just now.
#[tokio::test]
async fn an_open_repeated_after_the_window_ran_out_denies_then_opens_anew() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = windowed_sandbox(&engine).await;
    let before = calls(&engine).len();
    assert_eq!(open(&runner, &id, "w1", 1).await.status, 200);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let again = open(&runner, &id, "w1", 60_000).await;

    assert_eq!(again.status, 200);
    assert_eq!(calls(&engine)[before..], [OPEN, DENY, OPEN]);
    let recorded = runner
        .windows
        .current(&SandboxId::parse(&id).expect("id"))
        .expect("a window is recorded");
    assert!(recorded.expires > Instant::now(), "the window is a new one");
}

/// A host that answers the deny with the egress still open has not shut the window, so no new
/// one is opened over it and nothing is answered as open.
#[tokio::test]
async fn a_lapsed_window_the_host_does_not_shut_is_not_reopened() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = windowed_sandbox(&engine).await;
    let before = calls(&engine).len();
    assert_eq!(open(&runner, &id, "w1", 1).await.status, 200);
    tokio::time::sleep(Duration::from_millis(20)).await;
    script(
        &engine,
        vec![Ok(EgressSetOutcome {
            open: true,
            dns: false,
            changed: false,
        })],
    );

    let again = open(&runner, &id, "w1", 60_000).await;

    assert_eq!(again.status, 502);
    let answer: serde_json::Value = serde_json::from_slice(&again.body).expect("JSON");
    assert_eq!(answer["error"]["code"], "egress_flip_failed");
    assert_eq!(calls(&engine)[before..], [OPEN, DENY]);
    assert!(
        runner.windows.lapsed(&SandboxId::parse(&id).expect("id")),
        "the window stays on record, due, for the sweep"
    );
}
