//! HTTP/3 request bodies that stop short of what they declared.
//!
//! The requests are written as raw frames on a QUIC stream, because no HTTP/3 client will send
//! a DATA frame it does not finish.

use std::{
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use crate::{
    clients::{client_tls, create_when_ready, h3_request},
    control_plane::start_control_plane,
    facade::{Engine, opener},
    support::{TOKEN, config, eventually, scratch, snapshot, start_runner},
};

/// A complete create body: the runner launches a sandbox from it when it takes it for the body.
const CREATE: &[u8] = br#"{"size":"xs"}"#;

/// A QUIC variable-length integer below 2^14.
fn variable_integer(value: usize, out: &mut Vec<u8>) {
    let value = u16::try_from(value).expect("small");
    if value < 64 {
        out.push(u8::try_from(value).expect("one byte"));
    } else {
        assert!(value < 1 << 14);
        out.extend_from_slice(&(value | 0x4000).to_be_bytes());
    }
}

/// A QPACK field line whose name is a static table entry and whose value is written out.
fn field(name_index: u8, value: &str, out: &mut Vec<u8>) {
    if name_index < 15 {
        out.push(0x50 | name_index);
    } else {
        out.extend_from_slice(&[0x5f, name_index - 15]);
    }
    out.push(u8::try_from(value.len()).expect("short value"));
    assert!(value.len() < 127);
    out.extend_from_slice(value.as_bytes());
}

/// The HEADERS frame of a create, with a `Content-Length` when one is given.
fn create_headers(content_length: Option<usize>) -> Vec<u8> {
    // No dynamic table; then `:method POST` and `:scheme https` from the static table.
    let mut fields = vec![0, 0, 0xc0 | 0x14, 0xc0 | 0x17];
    field(0, "localhost", &mut fields);
    field(1, "/api/v1/sandboxes", &mut fields);
    field(84, &format!("Bearer {TOKEN}"), &mut fields);
    if let Some(length) = content_length {
        field(4, &length.to_string(), &mut fields);
    }
    let mut frame = vec![0x01];
    variable_integer(fields.len(), &mut frame);
    frame.extend_from_slice(&fields);
    frame
}

/// Sends a create whose one DATA frame declares `framed` bytes and carries [`CREATE`], then
/// finishes the stream; the answer's bytes, or `None` when the runner reset the stream.
async fn raw_create(
    address: SocketAddr,
    content_length: Option<usize>,
    framed: usize,
) -> Option<Vec<u8>> {
    let mut endpoint =
        quinn::Endpoint::client("127.0.0.1:0".parse().expect("address")).expect("endpoint");
    let crypto =
        quinn::crypto::rustls::QuicClientConfig::try_from(client_tls(&[b"h3"])).expect("QUIC TLS");
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(crypto)));
    let connection = endpoint
        .connect(address, "localhost")
        .expect("connect")
        .await
        .expect("QUIC handshake");
    let (mut send, mut recv) = connection.open_bi().await.expect("stream");
    let mut request = create_headers(content_length);
    request.push(0x00);
    variable_integer(framed, &mut request);
    request.extend_from_slice(CREATE);
    send.write_all(&request).await.expect("write");
    // Long enough for the runner to have read what was sent before the stream ends.
    tokio::time::sleep(Duration::from_millis(300)).await;
    send.finish().expect("finish");
    tokio::time::timeout(Duration::from_secs(10), recv.read_to_end(1 << 16))
        .await
        .expect("the runner ends the stream")
        .ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_http3_body_cut_short_is_refused_and_the_runner_keeps_serving() {
    let (control_plane, state) = start_control_plane().await;
    let engine = Arc::new(Engine::default());
    let journal = scratch("h3-truncated");
    let handle = start_runner(config(control_plane, &journal, 900), opener(&engine)).await;
    let address = handle.address;
    eventually("the feed connection", || !state.connections().is_empty()).await;
    snapshot(&state, 1);
    let created = create_when_ready(address, "").await;
    assert_eq!(created.status, 201, "{}", created.text);

    // The raw request is a real create when nothing is cut short.
    let whole = raw_create(address, Some(CREATE.len()), CREATE.len()).await;
    assert!(whole.is_some_and(|answer| !answer.is_empty()));
    assert_eq!(engine.launches.load(Ordering::SeqCst), 2);

    // A DATA frame that declares more than the stream carries: the stream ends inside it.
    let inside_a_frame = raw_create(address, None, CREATE.len() + 51).await;
    assert_eq!(inside_a_frame, None, "the stream is reset, not answered");
    // A whole frame that is shorter than the request's own Content-Length.
    let short_of_its_length = raw_create(address, Some(CREATE.len() + 51), CREATE.len()).await;
    assert_eq!(
        short_of_its_length, None,
        "the stream is reset, not answered"
    );
    assert_eq!(
        engine.launches.load(Ordering::SeqCst),
        2,
        "neither short body was taken for a complete create"
    );

    // The runner is still there, on HTTP/3, for the next request.
    let next = h3_request(address, "POST", "/api/v1/sandboxes", TOKEN, "").await;
    assert_eq!(next.status, 201, "{}", next.text);
    assert_eq!(engine.launches.load(Ordering::SeqCst), 3);
}
