//! Commands whose client went away while they waited for their sandbox.

use std::{sync::atomic::Ordering, time::Duration};

use crate::{
    clients::h2,
    files::sandbox,
    support::{TOKEN, eventually},
};

/// A caller that gave up on a command behind a long one sends it again, so the first one must
/// not run too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_whose_client_left_while_it_waited_never_runs() {
    let (engine, address, id) = sandbox().await;
    for route in ["exec", "exec/stream"] {
        let path = format!("/api/v1/sandboxes/{id}/{route}");
        let command = r#"{"command":"true"}"#;
        let ran = engine.executes.load(Ordering::SeqCst);
        engine.turn_held.store(true, Ordering::SeqCst);
        let asked = path.clone();
        let left =
            tokio::spawn(async move { h2(address, "POST", &asked, Some(TOKEN), command).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!left.is_finished(), "{route}: it waits for the sandbox");
        left.abort();
        assert!(left.await.is_err(), "{route}: the client is gone");
        tokio::time::sleep(Duration::from_secs(1)).await;

        engine.turn_held.store(false, Ordering::SeqCst);
        // The sandbox takes one command at a time, so this one waits until the first is over.
        let again = h2(address, "POST", &path, Some(TOKEN), command).await;
        assert_eq!(again.status, 200, "{route}: {}", again.text);
        eventually("the command sent again", || {
            engine.executes.load(Ordering::SeqCst) > ran
        })
        .await;
        assert_eq!(engine.executes.load(Ordering::SeqCst), ran + 1, "{route}");
    }
}
