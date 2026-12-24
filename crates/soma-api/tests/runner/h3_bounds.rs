//! What an HTTP/3 client can make the runner keep, in raw frames on every kind of stream.
//!
//! `h3` 0.0.8 keeps a frame other than DATA until all of it has arrived, whatever length it
//! declares, and does so before the runner has seen a request, let alone its key. A client that is
//! refused is told so while it sends; one that is not can send for as long as it likes, so each
//! case sends more than the bound and then waits to be refused.

use std::{sync::Arc, time::Duration};

use crate::{
    clients::{create_when_ready, h3_request, quic},
    control_plane::start_control_plane,
    facade::{Engine, opener},
    h3_truncated::create_headers,
    support::{TOKEN, config, eventually, scratch, snapshot, start_runner},
};

const FRAME_ERROR: u64 = 0x106;
const EXCESSIVE_LOAD: u64 = 0x107;
const REQUEST_REJECTED: u64 = 0x10b;
const REQUEST_INCOMPLETE: u64 = 0x10d;
/// A frame's length that no client means to send: 2^40, in eight bytes.
const ENDLESS: [u8; 8] = [0xc0, 0, 1, 0, 0, 0, 0, 0];

fn endless(kind: u8) -> Vec<u8> {
    [&[kind][..], &ENDLESS].concat()
}

async fn refused<T>(what: &str, waiting: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .unwrap_or_else(|_| panic!("the runner took {what} and went on reading"))
}

/// The code the runner reset a stream with, or `None` when it answered on it.
async fn reset(answer: &mut quinn::RecvStream) -> Option<u64> {
    match answer.read_to_end(1024).await {
        Err(quinn::ReadToEndError::Read(quinn::ReadError::Reset(code))) => Some(code.into_inner()),
        Ok(_) | Err(_) => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_stream_makes_the_runner_keep_what_a_frame_declares() {
    let (control_plane, state) = start_control_plane().await;
    let engine = Arc::new(Engine::default());
    let journal = scratch("h3-bounds");
    let handle = start_runner(config(control_plane, &journal, 900), opener(&engine)).await;
    let address = handle.address;
    eventually("the feed connection", || !state.connections().is_empty()).await;
    snapshot(&state, 1);
    // Until the key is known a request is refused with its body unread, frames and all.
    create_when_ready(address, "").await;
    let filler = vec![0_u8; 64 * 1024];

    // What nothing reads: the stream of a QPACK encoder. A key is what gives it a larger window.
    let unread = [vec![2], vec![0; 1024 * 1024]].concat();
    for keyed in [false, true] {
        let (_endpoint, connection) = quic(address).await;
        let mut request = connection.open_bi().await.expect("stream");
        if keyed {
            let sent = request.0.write_all(&create_headers(None)).await;
            sent.expect("the headers with a key");
        }
        let mut encoder = connection.open_uni().await.expect("stream");
        let mut taken = 0;
        while taken < unread.len()
            && let Ok(more) =
                tokio::time::timeout(Duration::from_secs(2), encoder.write(&unread[taken..])).await
        {
            taken += more.expect("the encoder stream");
        }
        let all = taken == unread.len();
        assert!(all == keyed && (keyed || taken <= 256 * 1024), "{taken}");
    }

    // Before any key is looked at: a header block, and a frame of a type nobody knows. Then after
    // the headers of a request that is let in, between and behind the frames of its body.
    let (_endpoint, connection) = quic(address).await;
    let in_a_body = [create_headers(None), vec![0, 1, b'{'], endless(0x21)].concat();
    // A frame that is over before its content is, which `h3` waits past the end of.
    let short = [&[0x07, 0][..], &endless(1)].concat();
    for (what, start, code) in [
        ("endless headers", endless(1), EXCESSIVE_LOAD),
        ("an endless unknown frame", endless(0x21), EXCESSIVE_LOAD),
        ("an endless frame in a body", in_a_body, EXCESSIVE_LOAD),
        ("a frame without its content", short, FRAME_ERROR),
        // What follows is the filler, which is empty DATA frames.
        (
            "unknown empty frames",
            [0x21, 0].repeat(100),
            EXCESSIVE_LOAD,
        ),
        ("empty DATA frames", create_headers(None), EXCESSIVE_LOAD),
    ] {
        let (mut send, mut recv) = connection.open_bi().await.expect("stream");
        send.write_all(&start).await.expect("the frame's header");
        // The refusal may already be there.
        let _sent = send.write_all(&filler).await;
        let stopped = refused(what, send.stopped()).await.expect("stopped");
        assert_eq!(stopped.map(quinn::VarInt::into_inner), Some(code), "{what}");
        assert_eq!(
            refused(what, reset(&mut recv)).await,
            Some(code),
            "{what}: a refused request is reset, not answered"
        );
    }

    // The control stream, which every client opens and no key is ever asked for on.
    let settings = [0, 4, 0];
    for (what, frame) in [
        ("an endless control frame", endless(0x21)),
        (
            "a control frame without its content",
            [&[0x0d, 0][..], &endless(0x21)].concat(),
        ),
    ] {
        let (_endpoint, connection) = quic(address).await;
        let mut control = connection.open_uni().await.expect("stream");
        let start = [&settings[..], &frame].concat();
        control.write_all(&start).await.expect("the control stream");
        let _sent = control.write_all(&filler).await;
        let _closed = refused(what, connection.closed()).await;
    }

    // Streams that end with no request on them cost what `h3` remembers of each, so the
    // connection stops taking requests. One it has taken is still answered.
    let (_endpoint, connection) = quic(address).await;
    let (mut create, mut answer) = connection.open_bi().await.expect("stream");
    let start = [create_headers(None), vec![0, 2, b'{']].concat();
    create.write_all(&start).await.expect("half a create");
    refused("streams without a request", async {
        loop {
            let (mut send, mut recv) = connection.open_bi().await.expect("still open");
            let _ended = send.finish();
            match reset(&mut recv).await {
                Some(REQUEST_INCOMPLETE) => {}
                code => break assert_eq!(code, Some(REQUEST_REJECTED)),
            }
        }
    })
    .await;
    let (mut send, mut recv) = connection.open_bi().await.expect("stream");
    let _sent = send.write_all(&create_headers(None)).await;
    let later = refused("a request after the last one", reset(&mut recv)).await;
    assert_eq!(later, Some(REQUEST_REJECTED));
    create
        .write_all(b"}")
        .await
        .expect("the rest of the create");
    create.finish().expect("finish");
    let answer = refused("the create", answer.read_to_end(1 << 16)).await;
    assert!(answer.is_ok_and(|answer| !answer.is_empty()));

    let next = h3_request(address, "GET", "/healthz", TOKEN, "").await;
    assert_eq!(next.status, 200, "{}", next.text);
}
