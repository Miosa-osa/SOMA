//! An upload that published nothing: its client went away, or its last step was refused.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::Bytes;

use super::{
    RunnerRequest,
    flow_tests::{Engine, call, created_id, runner},
};
use crate::runner::{
    body::{BodyFault, StreamedBody},
    keys::tests::TOKEN,
};

fn siblings(engine: &Engine) -> usize {
    let guest = engine.guest.lock().expect("guest");
    let paths = guest.nodes.keys();
    paths.filter(|path| path.contains(".soma-write-")).count()
}

async fn until(what: &str, held: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !held() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// The transport drops the request's future when its client resets the stream, and with it went
/// the only thing that would have removed the partly written sibling from the guest.
#[tokio::test]
async fn an_upload_whose_request_is_dropped_leaves_no_sibling_in_the_guest() {
    let start = "--Bnd\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\n/tmp/a\r\n--Bnd\r\n\
                 Content-Disposition: form-data; name=\"file\"; filename=\"a\"\r\n\r\n";
    for (method, action, content_type, start) in [
        (
            http::Method::POST,
            "upload",
            "multipart/form-data; boundary=Bnd",
            start,
        ),
        (
            http::Method::PUT,
            "raw?path=/tmp/a",
            "application/octet-stream",
            "",
        ),
    ] {
        let engine = Arc::new(Engine::default());
        let runner = Arc::new(runner(&engine, r#""*""#, "null"));
        let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
        let (feeder, streamed) = StreamedBody::channel();
        let (path, query) = action.split_once('?').unwrap_or((action, ""));
        let request = RunnerRequest {
            method,
            path: format!("/api/v1/sandboxes/{}/fs/{path}", created_id(&created)),
            query: Some(query.to_owned()),
            authorization: Some(format!("Bearer {TOKEN}")),
            body: Bytes::new(),
            received: Instant::now(),
            forwarded: false,
            upgrade: false,
            content_type: Some(content_type.to_owned()),
            content_encoding: None,
            accept_encoding: None,
            streamed: Some(streamed),
        };
        let serving = Arc::clone(&runner);
        let served = tokio::spawn(async move { serving.handle(request).await });
        let sender = feeder.wait().await.expect("the route takes the body");
        let mut sent = start.as_bytes().to_vec();
        sent.resize(sent.len() + soma::MAX_FILE_BYTES + 1024, b'x');
        sender.send(Ok(sent.into())).await.expect("the route reads");
        until("no transfer reached the guest", || siblings(&engine) == 1).await;

        served.abort();
        assert!(served.await.is_err(), "the request is gone");
        // The transport reads the reset stream next. Nobody may be left to be told.
        let _told = sender.send(Err(BodyFault::Broken)).await;
        until("the sibling was left behind", || siblings(&engine) == 0).await;
        let guest = engine.guest.lock().expect("guest");
        assert!(guest.file("/tmp/a").is_none(), "nothing was published");
    }
}

/// An empty file's sibling is made by the publish itself, on a facade lease of its own.
#[tokio::test]
async fn an_empty_upload_that_cannot_be_published_leaves_no_sibling_in_the_guest() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    engine.guest.lock().expect("guest").refuse_renames = Some(soma::FileRefusal::Denied);
    let path = format!(
        "/api/v1/sandboxes/{}/fs/raw?path=/tmp/a",
        created_id(&created)
    );

    let refused = call(&runner, http::Method::PUT, &path, "").await;

    assert_eq!(refused.status, 403);
    let log = engine.guest.lock().expect("guest").log.clone();
    assert!(log.iter().any(|name| name.contains("rename")), "{log:?}");
    assert_eq!(siblings(&engine), 0);
}

/// A save waited behind a command, its client left and saved again, and the old one was then
/// published over the newer one.
#[tokio::test]
async fn a_write_whose_client_went_away_never_reaches_its_target() {
    let engine = Arc::new(Engine::default());
    let runner = Arc::new(runner(&engine, r#""*""#, "null"));
    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "{}").await;
    // One write is several guest operations, so its client leaves with most of them to come.
    *engine.file_delay.lock().expect("delay") = Duration::from_millis(300);
    let path = format!("/api/v1/sandboxes/{}/fs/write", created_id(&created));
    let body = r#"{"path":"/tmp/a","content_base64":"b2xk"}"#;
    let serving = Arc::clone(&runner);
    let served = tokio::spawn(async move { call(&serving, http::Method::POST, &path, body).await });
    let begun = || !engine.guest.lock().expect("guest").log.is_empty();
    until("the write never began", begun).await;

    served.abort();
    assert!(served.await.is_err(), "the request is gone");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let guest = engine.guest.lock().expect("guest");
    assert!(guest.file("/tmp/a").is_none(), "{:?}", guest.log);
    drop(guest);
    assert_eq!(siblings(&engine), 0);
}
