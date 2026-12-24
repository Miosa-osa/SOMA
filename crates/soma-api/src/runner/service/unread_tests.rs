//! What answers nobody reads cost, and whom.

use std::{sync::Arc, time::Duration};

use super::{
    RunnerResponse,
    flow_tests::{Engine, StreamScript, body_of, call, created_id, runner},
    transfer_tests::{created, drained},
};
use crate::runner::{
    keys::tests::TENANT,
    limits::STREAM_STALL_TIMEOUT,
    unread::{MAX_TENANT_ANSWER_BYTES, OWN_STREAM_BYTES, PIECE_COST},
};

const FILE: usize = 32 * 1024 * 1024;

/// A place is held only while its call runs, so a client that asked for a large file again and
/// again on one connection and read nothing had one answer more kept with every request.
#[tokio::test]
async fn a_tenant_is_refused_new_calls_while_it_leaves_its_answers_unread() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    engine
        .guest
        .lock()
        .expect("guest")
        .seed_file("/tmp/a", &vec![b'a'; FILE]);
    let sandbox = format!("/api/v1/sandboxes/{id}");
    let read = format!("{sandbox}/fs/read?path=/tmp/a");
    let mut unread: Vec<RunnerResponse> = Vec::new();
    let refused = loop {
        let answer = call(&runner, http::Method::GET, &read, "").await;
        if answer.status != 200 {
            break answer;
        }
        unread.push(answer);
        assert!(unread.len() * FILE <= MAX_TENANT_ANSWER_BYTES);
    };
    let code = body_of(&refused)["error"]["code"].clone();
    assert_eq!((refused.status, code.as_str()), (429, Some("TENANT_BUSY")));

    // The transport has the bytes and hyper has dropped the response: they are still there.
    let mut first = unread.remove(0);
    let bytes = first.take_body();
    drop(first);
    assert_eq!(
        call(&runner, http::Method::GET, &read, "").await.status,
        429
    );
    drop(bytes);
    assert_eq!(
        call(&runner, http::Method::GET, &read, "").await.status,
        200
    );
}

/// A tenant with one client that does not read could not extend, look at or shut the network of
/// its other sandboxes, and lost them for being idle.
#[tokio::test]
async fn a_tenant_with_its_answers_unread_keeps_its_sandboxes_and_may_end_them() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let body =
        r#"{"timeout_sec":0,"idle_timeout_sec":1,"network":{"egress":"denied","windowed":true}}"#;
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", body).await;
    let sandbox = format!("/api/v1/sandboxes/{}", created_id(&created));
    let egress = format!("{sandbox}/network/egress");
    let window = r#"{"egress":"internet","ttl_ms":60000,"window_id":"w1"}"#;
    let opened = call(&runner, http::Method::POST, &egress, window).await;
    assert_eq!(opened.status, 200);

    let unread = runner.unread.account(TENANT).owe(MAX_TENANT_ANSWER_BYTES);
    // A call that is refused is a use of its sandbox all the same.
    let command = format!("{sandbox}/exec");
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let refused = call(&runner, http::Method::POST, &command, r#"{"command":"a"}"#).await;
        assert_eq!(refused.status, 429);
        runner.reap().await;
    }
    for (method, path, body) in [
        (http::Method::PATCH, &sandbox, r#"{"timeout":600}"#),
        (http::Method::GET, &sandbox, ""),
        (http::Method::DELETE, &format!("{egress}/w1"), ""),
        (http::Method::DELETE, &sandbox, ""),
    ] {
        let served = call(&runner, method.clone(), path, body).await;
        assert!(served.status < 300, "{method} {path}: {}", served.status);
    }
    drop(unread);
}

/// Downloads nobody reads hold a share and no more, and one that is read gets its whole file.
#[tokio::test]
async fn downloads_nobody_reads_stop_reading_ahead_and_are_whole_when_they_are_read() {
    const DOWNLOADS: usize = 12;
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let file: Vec<u8> = (0..=250).cycle().take(FILE).collect();
    engine
        .guest
        .lock()
        .expect("guest")
        .seed_file("/tmp/a", &file);
    let path = format!("/api/v1/sandboxes/{id}/fs/download?path=/tmp/a");
    let mut downloads = Vec::new();
    for _ in 0..DOWNLOADS {
        downloads.push(call(&runner, http::Method::GET, &path, "").await);
    }
    let account = runner.unread.account(TENANT);
    let mut before = usize::MAX;
    while before != account.held() {
        before = account.held();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let most = MAX_TENANT_ANSWER_BYTES / 2
        + soma::MAX_FILE_BYTES
        + DOWNLOADS * (OWN_STREAM_BYTES + 2 * PIECE_COST);
    assert!(before > 0 && before <= most, "{before}");
    assert!(!account.full(), "and nothing else of the tenant is refused");

    let (bytes, complete) = drained(downloads.pop().expect("a download")).await;
    assert!(complete && bytes == file, "{} bytes", bytes.len());
}

/// What was ahead of a stream's next small piece had to be read within one limit, so a client that
/// read at a steady pace lost its download to what its tenant's other clients left unread.
#[tokio::test(start_paused = true)]
async fn a_slow_reader_gets_all_of_its_download_whatever_its_tenant_leaves_unread() {
    // Four transfers wait for the reader and one more behind them: five limits' worth, nearly.
    let pace = |bytes: usize| {
        STREAM_STALL_TIMEOUT
            .mul_f64(0.9 * f64::from(u32::try_from(bytes).expect("a piece")))
            .div_f64(f64::from(
                u32::try_from(soma::MAX_FILE_BYTES).expect("a piece"),
            ))
    };
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    engine
        .guest
        .lock()
        .expect("guest")
        .seed_file("/tmp/a", &vec![b'a'; FILE]);
    let path = format!("/api/v1/sandboxes/{id}/fs/download?path=/tmp/a");
    let mut download = call(&runner, http::Method::GET, &path, "").await;
    let mut stream = download.stream.take().expect("a body");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _others = runner
        .unread
        .account(TENANT)
        .owe(MAX_TENANT_ANSWER_BYTES / 2);
    let mut read = 0;
    while let Some(piece) = stream.recv().await {
        tokio::time::sleep(pace(piece.len())).await;
        read += piece.len();
    }
    assert_eq!(read, FILE);
}

/// The output of a command has one time limit in all, and what the tenant's other clients left
/// unread used it up: beside them a stream had 256 KiB on its way and waited a round trip for more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_stream_does_not_wait_for_what_its_tenant_leaves_unread() {
    const EVENTS: usize = 1_000;
    let engine = Arc::new(Engine::default());
    let (release, gate) = std::sync::mpsc::channel();
    *engine.stream_script.lock().expect("script") = Some(StreamScript {
        chunks: vec![(soma::OutputChannel::Stdout, b"a".to_vec()); EVENTS],
        gate,
    });
    release.send(()).expect("the command does not wait");
    let runner = runner(&engine, r#""*""#, "null");
    let id = created(&runner).await;
    let account = runner.unread.account(TENANT);
    let _others = account.owe(MAX_TENANT_ANSWER_BYTES / 2);
    let path = format!("/api/v1/sandboxes/{id}/exec/stream");
    let mut streamed = call(&runner, http::Method::POST, &path, r#"{"command":"a"}"#).await;
    let mut stream = streamed.stream.take().expect("a body");
    // Taken as they come, and still on their way to the client when the last one is made.
    let mut events = Vec::new();
    while let Some(event) = stream.recv().await {
        events.push(event);
    }
    let last = String::from_utf8_lossy(events.last().expect("events"));
    assert!(last.starts_with("event: exit"), "{last}");
    assert!(events.len() > EVENTS);
}
