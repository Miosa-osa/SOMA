//! Answers whose reader stops, over the link to an owner as `Peers` opens it (mTLS and HTTP/2 on
//! loopback), and the pace a reader is held to on a clock the test moves.

use std::{
    convert::Infallible,
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::sync::mpsc;

use super::relay;
use crate::runner::{
    config::PeersConfig,
    limits::{MAX_STREAMS_PER_CONNECTION, PEER_STREAM_WINDOW_BYTES, STREAM_STALL_TIMEOUT},
    peers::{Forwarded, Peers},
    service::{RunnerRequest, RunnerResponse},
    tls::CertificateStore,
    unread::Stream,
};

/// What the owner was asked to produce.
#[derive(Default)]
struct Produced {
    links: AtomicUsize,
    frames: AtomicUsize,
    open: AtomicUsize,
}

/// `left` frames of `size` bytes.
struct Frames {
    left: usize,
    size: usize,
    produced: Arc<Produced>,
}

impl Frames {
    fn new(left: usize, size: usize, produced: &Arc<Produced>) -> Self {
        produced.open.fetch_add(1, Ordering::SeqCst);
        Self {
            left,
            size,
            produced: Arc::clone(produced),
        }
    }
}

impl Body for Frames {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.left == 0 {
            return Poll::Ready(None);
        }
        self.left -= 1;
        self.produced.frames.fetch_add(1, Ordering::SeqCst);
        Poll::Ready(Some(Ok(Frame::data(Bytes::from(vec![0; self.size])))))
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        self.produced.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The smallest event a command's stream carries, one byte of output.
const EVENT: usize = b"event: stdout\ndata: {\"text\":\"x\"}\n\n".len();

/// An owner answering `/endless`, `/events` and `/bytes` with frames of 16 KiB, of one small event
/// and of one byte that never end, and anything else with one frame, and the peers that reach it
/// as host `a`.
async fn owner() -> (Peers, Arc<Produced>) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runner");
    let shown = CertificateStore::load(fixtures.join("peer.pem"), fixtures.join("peer-key.pem"));
    let shown = Arc::new(shown.expect("certificate"));
    let tls = shown.server_config(&[b"h2"], false).expect("TLS");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let produced = Arc::new(Produced::default());
    let counted = Arc::clone(&produced);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counted.links.fetch_add(1, Ordering::SeqCst);
            let (acceptor, counted) = (acceptor.clone(), Arc::clone(&counted));
            tokio::spawn(async move {
                let stream = acceptor.accept(stream).await.expect("TLS");
                let service =
                    hyper::service::service_fn(move |request: http::Request<Incoming>| {
                        let body = match request.uri().path() {
                            "/endless" => Frames::new(usize::MAX, 16 * 1024, &counted),
                            "/events" => Frames::new(usize::MAX, EVENT, &counted),
                            "/bytes" => Frames::new(usize::MAX, 1, &counted),
                            _ => Frames::new(1, 5, &Arc::default()),
                        };
                        async { Ok::<_, Infallible>(http::Response::new(body)) }
                    });
                let _ended = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .max_concurrent_streams(MAX_STREAMS_PER_CONNECTION)
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    let config: PeersConfig = serde_json::from_value(serde_json::json!({
        "listen": "127.0.0.1:0",
        "ca": fixtures.join("ca.pem"),
        "certificate": fixtures.join("peer.pem"),
        "private_key": fixtures.join("peer-key.pem"),
        "runners": {"a": {"address": address.to_string(), "server_name": "localhost"}},
    }))
    .expect("peers");
    let mut peers = Peers::new(&config, &shown).expect("peers");
    // Use a 64 KiB stream window here so the 1-byte `/bytes` frame test runs in milliseconds
    // while production keeps the 4 MiB stream window verified below.
    peers.window_override = Some((64 * 1024, 32 * 1024 * 1024));
    (peers, produced)
}

async fn ask(peers: &Peers, path: &str) -> RunnerResponse {
    let request = RunnerRequest {
        method: http::Method::GET,
        path: path.to_owned(),
        query: None,
        authorization: None,
        body: Bytes::new(),
        received: Instant::now(),
        forwarded: false,
        upgrade: false,
        content_type: None,
        content_encoding: None,
        accept_encoding: None,
        streamed: None,
    };
    match peers.forward('a', &request, Stream::alone()).await {
        Forwarded::Answered(response) => *response,
        Forwarded::NotSent | Forwarded::Unanswered => panic!("the owner answers"),
    }
}

/// Until every unread answer has taken all it can have in flight.
async fn settled(produced: &Produced) {
    let mut before = 0;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let now = produced.frames.load(Ordering::SeqCst);
        if now == before {
            return;
        }
        before = now;
    }
}

/// Reads `frames` more frames of an answer that must not have been cut.
async fn read_on(answer: &mut RunnerResponse, frames: usize) {
    let stream = answer.stream.as_mut().expect("a body");
    for _ in 0..frames {
        tokio::time::timeout(Duration::from_secs(10), stream.recv())
            .await
            .expect("the answer goes on")
            .expect("the answer was cut");
    }
}

/// Every answer of one owner shared one connection. Three unread answers used up its window, and
/// then some forty unread streams of small events used up what `h2` allows small frames to cost,
/// which closed it under every other caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_nobody_reads_neither_starve_nor_cut_the_others() {
    let (peers, produced) = owner().await;
    let mut other = ask(&peers, "/endless").await;
    read_on(&mut other, 1).await;
    let mut unread = Vec::new();
    for path in ["/endless", "/events"] {
        for _ in 0..64 {
            unread.push(ask(&peers, path).await);
        }
    }
    unread.push(ask(&peers, "/bytes").await);
    settled(&produced).await;

    read_on(&mut other, 200).await;
    read_on(&mut ask(&peers, "/short").await, 1).await;
    // Nor is an unread answer itself cut, in frames of any size: what was in flight arrives, and
    // more after it.
    // Production peer links use a 4 MiB stream window; this test overrides to 64 KiB so
    // draining two full windows of 1-byte frames completes quickly.
    assert_eq!(PEER_STREAM_WINDOW_BYTES, 4 * 1024 * 1024);
    let window = 64 * 1024;
    read_on(unread.last_mut().expect("the one of bytes"), 2 * window).await;
    assert_eq!(produced.open.load(Ordering::SeqCst), 130, "none had ended");
}

/// `h2` closes a connection once a thousand frames have arrived for streams it reset and forgot,
/// so clients that left their downloads cut every other caller's answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_given_up_do_not_cut_the_others() {
    let (peers, produced) = owner().await;
    let peers = Arc::new(peers);
    let mut other = ask(&peers, "/endless").await;
    for _ in 0..3 {
        // Each leaves as its answer begins to arrive, so the owner is still sending.
        let mut leaving = tokio::task::JoinSet::new();
        for _ in 0..100 {
            let peers = Arc::clone(&peers);
            leaving.spawn(async move { drop(ask(&peers, "/endless").await) });
        }
        leaving.join_all().await;
        read_on(&mut other, 200).await;
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while produced.open.load(Ordering::SeqCst) > 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the owner stops producing what was given up");

    // A link whose answer was passed on whole is used again, and one that was given up is not.
    let before = produced.links.load(Ordering::SeqCst);
    for _ in 0..20 {
        let mut short = ask(&peers, "/short").await.stream.expect("a body");
        while short.recv().await.is_some() {}
    }
    assert_eq!(produced.links.load(Ordering::SeqCst), before + 1);
}

/// The relay waited for its reader without a limit, so the owner's stream, and what it held there,
/// lasted for as long as the client kept its connection open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_nobody_reads_is_given_up_at_the_owner_and_cut_short_here() {
    let (mut peers, produced) = owner().await;
    peers.stall = Duration::from_millis(100);
    let mut unread = ask(&peers, "/endless").await;

    tokio::time::timeout(Duration::from_secs(10), async {
        while produced.open.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the owner's stream is reset");

    let stream = unread.stream.as_mut().expect("a body");
    while stream.recv().await.is_some() {}
    let complete = unread.complete.expect("the relay's word");
    assert!(!complete.load(Ordering::Acquire), "not a whole answer");
}

/// Relays `count` frames of `size` bytes to a reader that takes one every `pace`, and answers
/// whether all were passed on and how long that took.
async fn paced(count: usize, size: usize, pace: Duration) -> (bool, Duration) {
    let (sender, mut stream) = mpsc::channel(1);
    let began = tokio::time::Instant::now();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(pace).await;
            if stream.recv().await.is_none() {
                return;
            }
        }
    });
    let body = Frames::new(count, size, &Arc::default());
    let whole = relay(body, &sender, &Stream::alone()).await;
    (whole, began.elapsed())
}

#[tokio::test(start_paused = true)]
async fn a_reader_is_held_to_a_pace_and_not_to_each_frame_or_to_the_whole_answer() {
    // Every frame just in time, and next to nothing taken.
    let (whole, took) = paced(1_000, 1_024, STREAM_STALL_TIMEOUT / 2).await;
    assert!(!whole);
    assert!(took <= STREAM_STALL_TIMEOUT * 2, "{took:?}");

    // A file of eight pieces, each taken within the limit and all of them together far past it.
    let (whole, took) = paced(32, soma::MAX_FILE_BYTES / 4, STREAM_STALL_TIMEOUT / 6).await;
    assert!(whole);
    assert!(took > STREAM_STALL_TIMEOUT * 4, "{took:?}");
}
