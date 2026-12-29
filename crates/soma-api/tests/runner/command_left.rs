//! Commands whose client went away while they waited for their sandbox, and file calls that waited
//! as long as one may.

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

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

/// A client with the usual limit of 30 seconds could not tell whether its save was made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_call_behind_a_long_command_is_told_to_retry_and_did_nothing() {
    let (engine, address, id) = sandbox().await;
    *engine.busy_from.lock().expect("busy") = Some(0);
    let calls = [
        (
            "PUT",
            "fs/raw?path=/tmp/a",
            "contents",
            r#""code":"SANDBOX_BUSY""#,
        ),
        (
            "POST",
            "fs/write",
            r#"{"path":"/tmp/b","content":"new"}"#,
            r#""code":"SANDBOX_BUSY""#,
        ),
        (
            "GET",
            "fs/download?path=/tmp/c",
            "",
            r#""code":"SANDBOX_BUSY""#,
        ),
        (
            "POST",
            "filesystem/write",
            r#"{"path":"/tmp/d","content":"bmV3"}"#,
            r#""code":"turn_busy""#,
        ),
    ];
    let started = Instant::now();
    let asked = calls.map(|(method, route, body, code)| {
        let path = format!("/api/v1/sandboxes/{id}/{route}");
        tokio::spawn(async move {
            let answer = h2(address, method, &path, Some(TOKEN), body).await;
            (route, code, answer, started.elapsed().as_secs())
        })
    });
    for call in asked {
        let answered = tokio::time::timeout(Duration::from_secs(60), call).await;
        let (route, code, answer, waited) = answered.expect("an answer").expect("the call");
        assert_eq!(answer.status, 429, "{route}: {}", answer.text);
        assert!(answer.text.contains(code), "{route}: {}", answer.text);
        assert!(answer.text.contains(r#""retryable":true"#), "{route}");
        assert!((20..29).contains(&waited), "{route} waited {waited} s");
    }
    *engine.busy_from.lock().expect("busy") = None;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(engine.files.lock().expect("files").is_empty());
}
