//! An open, and the sweep or a lost record beside it: the host is never left open with nothing
//! on record to close it.

use std::{sync::Arc, time::Duration};

use soma_local::{EgressSetFailure, EgressSetOutcome};

use super::{calls, network, open, script, swept, windowed_sandbox};
use crate::runner::{ids::SandboxId, service::flow_tests::Engine};

const OPEN: (bool, bool) = (true, true);
const DENY: (bool, bool) = (false, false);
/// How long the host takes over one change, as one busy with a command does.
const SLOW: Duration = Duration::from_millis(300);

/// A window lapses, and the caller opens it again just as the sweep comes by. Both used to ask
/// the host to deny it; the sweep's answer came back after the open had recorded its new
/// window, and wiped it, so the open answered `502` while the host stayed open with nothing on
/// record to close it. The sweep now leaves a sandbox whose egress is being changed alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_sweep_beside_an_open_of_a_lapsed_window_does_not_wipe_the_new_one() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = windowed_sandbox(&engine).await;
    let runner = Arc::new(runner);
    let before = calls(&engine).len();
    assert_eq!(open(&runner, &id, "w1", 1).await.status, 200);
    tokio::time::sleep(Duration::from_millis(20)).await;
    *engine.host_delay.lock().expect("delay") = SLOW;

    let opening = {
        let (runner, id) = (Arc::clone(&runner), id.clone());
        tokio::spawn(async move { open(&runner, &id, "w1", 60_000).await })
    };
    tokio::time::sleep(SLOW / 3).await;
    swept(&runner).await;
    let again = opening.await.expect("the open is answered");

    assert_eq!(again.status, 200);
    assert_eq!(calls(&engine)[before..], [OPEN, DENY, OPEN]);
    assert_eq!(network(&runner, &id).await["window_id"], "w1");
    // The next sweep finds a window with time left, and no turn left behind.
    *engine.host_delay.lock().expect("delay") = Duration::ZERO;
    swept(&runner).await;
    assert_eq!(calls(&engine).len(), before + 3);
    assert_eq!(runner.egress_turns.recorded(), 0);
}

/// The record of a window goes while the host is being asked to open it. The host is open and
/// nothing on record would close it, so the open asks the host to deny before it answers, and
/// a deny the host does not confirm is left on record for the sweep.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_whose_record_went_meanwhile_is_denied_again_and_owed_to_the_sweep() {
    let engine = Arc::new(Engine::default());
    let (runner, id) = windowed_sandbox(&engine).await;
    let runner = Arc::new(runner);
    let sandbox = SandboxId::parse(&id).expect("id");
    let before = calls(&engine).len();
    *engine.host_delay.lock().expect("delay") = SLOW;
    let opened = Ok(EgressSetOutcome {
        open: true,
        dns: true,
        changed: true,
    });
    script(&engine, vec![opened, Err(EgressSetFailure::Unavailable)]);

    let opening = {
        let (runner, id) = (Arc::clone(&runner), id.clone());
        tokio::spawn(async move { open(&runner, &id, "w1", 60_000).await })
    };
    tokio::time::sleep(SLOW / 3).await;
    runner.windows.closed(&sandbox);
    let refused = opening.await.expect("the open is answered");

    assert_eq!(refused.status, 502);
    assert_eq!(calls(&engine)[before..], [OPEN, DENY]);
    assert!(runner.windows.lapsed(&sandbox), "the deny is still owed");
    *engine.host_delay.lock().expect("delay") = Duration::ZERO;
    swept(&runner).await;
    assert_eq!(calls(&engine)[before..], [OPEN, DENY, DENY]);
    assert!(runner.windows.current(&sandbox).is_none());
}
