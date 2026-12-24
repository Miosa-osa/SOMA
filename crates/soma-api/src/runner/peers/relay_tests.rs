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
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::sync::mpsc;

use super::{PIECE, relay};
use crate::runner::{
    config::PeersConfig,
    limits::{MAX_STREAMS_PER_CONNECTION, STREAM_STALL_TIMEOUT},
    peers::{Forwarded, Peers},
    service::{RunnerRequest, RunnerResponse},
};

/// What the owner was asked to produce.
#[derive(Default)]
struct Produced {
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

/// An owner answering `/endless` with a body that never ends and anything else with one frame,
/// and the peers that reach it as host `a`.
async fn owner() -> (Peers, Arc<Produced>) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runner");
    let chain = CertificateDer::pem_file_iter(fixtures.join("peer.pem"))
        .expect("chain")
        .collect::<Result<Vec<_>, _>>()
        .expect("certificates");
    let key = PrivateKeyDer::from_pem_file(fixtures.join("peer-key.pem")).expect("key");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .expect("certificate");
    tls.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let produced = Arc::new(Produced::default());
    let counted = Arc::clone(&produced);
    tokio::spawn(async move {
        // One link: a runner opens no second one while the first is live.
        let (stream, _) = listener.accept().await.expect("a link");
        let stream = acceptor.accept(stream).await.expect("TLS");
        let service = hyper::service::service_fn(move |request: http::Request<Incoming>| {
            let body = match request.uri().path() {
                "/endless" => Frames::new(usize::MAX, 16 * 1024, &counted),
                _ => Frames::new(1, 5, &Arc::default()),
            };
            async { Ok::<_, Infallible>(http::Response::new(body)) }
        });
        let _ended = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .max_concurrent_streams(MAX_STREAMS_PER_CONNECTION)
            .serve_connection(TokioIo::new(stream), service)
            .await;
    });
    let config: PeersConfig = serde_json::from_value(serde_json::json!({
        "listen": "127.0.0.1:0",
        "ca": fixtures.join("ca.pem"),
        "certificate": fixtures.join("peer.pem"),
        "private_key": fixtures.join("peer-key.pem"),
        "runners": {"a": {"address": address.to_string(), "server_name": "localhost"}},
    }))
    .expect("peers");
    (Peers::new(&config).expect("peers"), produced)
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
        streamed: None,
    };
    match peers.forward('a', &request).await {
        Forwarded::Answered(response) => *response,
        Forwarded::NotSent | Forwarded::Unanswered => panic!("the owner answers"),
    }
}

/// Every answer of one owner shares one connection and its window. Three answers nobody read used
/// it up, and every other caller then got a status line and no body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_nobody_reads_leave_room_on_the_link_for_one_that_is_read() {
    let (peers, produced) = owner().await;
    let mut unread = Vec::new();
    for _ in 0..32 {
        unread.push(ask(&peers, "/endless").await);
    }
    // Until every stalled answer has taken all it can have in flight.
    let mut before = 0;
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let now = produced.frames.load(Ordering::SeqCst);
        if now == before {
            break;
        }
        before = now;
    }

    let mut read = ask(&peers, "/short").await.stream.expect("a body");
    let body = tokio::time::timeout(Duration::from_secs(5), read.recv())
        .await
        .expect("the body arrives while the others are unread");
    assert_eq!(body.expect("a frame").len(), 5);
    assert_eq!(produced.open.load(Ordering::SeqCst), 32, "none had ended");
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
    let whole = relay(body, &sender, STREAM_STALL_TIMEOUT).await;
    (whole, began.elapsed())
}

#[tokio::test(start_paused = true)]
async fn a_reader_is_held_to_a_pace_and_not_to_each_frame_or_to_the_whole_answer() {
    // Every frame just in time, and next to nothing taken.
    let (whole, took) = paced(1_000, 1_024, STREAM_STALL_TIMEOUT / 2).await;
    assert!(!whole);
    assert!(took <= STREAM_STALL_TIMEOUT * 2, "{took:?}");

    // A file of eight pieces, each taken within the limit and all of them together far past it.
    let (whole, took) = paced(32, PIECE / 4, STREAM_STALL_TIMEOUT / 6).await;
    assert!(whole);
    assert!(took > STREAM_STALL_TIMEOUT * 4, "{took:?}");
}
