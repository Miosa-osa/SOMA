//! Clients that ask and do not take the answer, over real connections and a clock the test moves.

use std::{
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Empty};
use hyper::client::conn::http2::SendRequest;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls_pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf},
    task::JoinHandle,
};

use super::{
    Runner,
    flow_tests::{Engine, runner},
    transfer_tests::created,
};
use crate::runner::{
    keys::tests::{TENANT, TOKEN},
    limits::{ANSWER_PIECE_BYTES, ANSWER_STALL_TIMEOUT, IDLE_TIMEOUT, PerIp},
    quic::{bind_quic, serve_quic},
    tls::CertificateStore,
    transport::serve_tls,
};

/// A runner whose one sandbox holds `/tmp/<name>` for each name and length, and that sandbox's path.
async fn holding(files: &[(&str, usize)]) -> (Arc<Runner>, String) {
    let engine = Arc::new(Engine::default());
    let runner = Arc::new(runner(&engine, r#""*""#, "null"));
    let id = created(&runner).await;
    for (name, length) in files {
        engine
            .guest
            .lock()
            .expect("guest")
            .seed_file(&format!("/tmp/{name}"), &vec![b'a'; *length]);
    }
    (runner, format!("/api/v1/sandboxes/{id}"))
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/runner")
        .join(name)
}

fn certificates() -> Arc<CertificateStore> {
    let store = CertificateStore::load(fixture("server.pem"), fixture("server-key.pem"));
    Arc::new(store.expect("the server's certificate"))
}

fn client_tls(protocol: &[u8]) -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    let ca = CertificateDer::from_pem_file(fixture("ca.pem")).expect("the CA");
    roots.add(ca).expect("a root");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![protocol.to_vec()];
    tls
}

fn get(path: &str) -> http::request::Builder {
    http::Request::get(format!("https://localhost{path}"))
        .header(http::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
}

/// A client's end of a connection, which reads nothing more once it is `deaf`.
struct Ear {
    socket: DuplexStream,
    deaf: Arc<AtomicBool>,
}

impl AsyncRead for Ear {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.deaf.load(Ordering::SeqCst) {
            return Poll::Pending;
        }
        Pin::new(&mut self.socket).poll_read(context, buffer)
    }
}

impl AsyncWrite for Ear {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(context)
    }
}

struct Client {
    requests: SendRequest<Empty<Bytes>>,
    deaf: Arc<AtomicBool>,
    /// The runner's side of the connection.
    served: JoinHandle<()>,
}

impl Client {
    /// An HTTP/2 connection over TLS whose streams give the runner `window` bytes of room each.
    async fn connect(runner: &Arc<Runner>, window: u32) -> Self {
        let (socket, theirs) = tokio::io::duplex(4 * 1024);
        let tls = certificates().server_config(&[b"h2"], false).expect("TLS");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let runner = Arc::clone(runner);
        let served = tokio::spawn(async move { serve_tls(theirs, &acceptor, runner, None).await });
        let deaf = Arc::new(AtomicBool::new(false));
        let ear = Ear {
            socket,
            deaf: Arc::clone(&deaf),
        };
        let name = ServerName::try_from("localhost").expect("a name");
        let tls = tokio_rustls::TlsConnector::from(Arc::new(client_tls(b"h2")));
        let tls = tls.connect(name, ear).await.expect("a handshake");
        let mut http2 = hyper::client::conn::http2::Builder::new(TokioExecutor::new());
        http2.initial_stream_window_size(window);
        let (requests, connection) = http2.handshake(TokioIo::new(tls)).await.expect("HTTP/2");
        tokio::spawn(connection);
        Self {
            requests,
            deaf,
            served,
        }
    }

    fn get(
        &mut self,
        path: &str,
    ) -> impl Future<Output = hyper::Result<http::Response<hyper::body::Incoming>>> + use<> {
        let request = get(path).body(Empty::new()).expect("a request");
        self.requests.send_request(request)
    }
}

/// Hyper holds a piece of an answer until the client makes room and looks at nothing else, so an
/// answer nobody takes stayed, and its stream with it, for as long as the connection did.
#[tokio::test(start_paused = true)]
async fn an_answer_nobody_takes_is_reset_and_its_connection_serves_on() {
    let (runner, sandbox) = holding(&[("small", 40_000), ("large", 1_000_000)]).await;
    let unread = runner.unread.account(TENANT);
    // Room for a part of the first piece, of which the small answer has no more than one.
    let mut client = Client::connect(&runner, 2_000).await;
    let mut left = Vec::new();
    for call in ["read", "download"] {
        for name in ["small", "large"] {
            let path = format!("{sandbox}/fs/{call}?path=/tmp/{name}");
            let answer = client.get(&path).await.expect("an answer");
            assert_eq!(answer.status(), 200);
            left.push(answer.into_body());
        }
    }
    tokio::time::sleep(ANSWER_STALL_TIMEOUT / 2).await;
    assert!(unread.held() > 2_000_000, "{}", unread.held());

    // One that takes a piece every now and then is only slow, and gets all of its answer.
    let mut slow = client
        .get(&format!("{sandbox}/fs/read?path=/tmp/large"))
        .await
        .expect("an answer")
        .into_body();
    let (mut taken, mut since) = (0, 0);
    while let Some(frame) = slow.frame().await {
        let length = frame.expect("the answer is not cut").into_data();
        let length = length.expect("bytes").len();
        (taken, since) = (taken + length, since + length);
        if since > ANSWER_PIECE_BYTES {
            since = 0;
            tokio::time::sleep(ANSWER_STALL_TIMEOUT / 2).await;
        }
    }
    assert!(taken > 1_000_000);

    assert_eq!(unread.held(), 0);
    for body in left {
        assert!(body.collect().await.is_err(), "reset, and not ended");
    }
    let answer = client.get(&sandbox).await.expect("the connection is there");
    assert_eq!(answer.status(), 200);
    assert!(answer.into_body().collect().await.is_ok());
}

/// The last piece of an answer was handed over with room for one byte of it. A short one was not
/// timed after that, and kept the whole answer for as long as the connection.
#[tokio::test(start_paused = true)]
async fn the_end_of_an_answer_nobody_takes_does_not_keep_the_rest() {
    let (runner, sandbox) = holding(&[("a", ANSWER_PIECE_BYTES + 500)]).await;
    let window = u32::try_from(ANSWER_PIECE_BYTES).expect("a window") + 1;
    let mut client = Client::connect(&runner, window).await;
    let read = format!("{sandbox}/fs/read?path=/tmp/a");
    let left = client.get(&read).await.expect("an answer").into_body();
    tokio::time::sleep(ANSWER_STALL_TIMEOUT * 2).await;
    assert_eq!(runner.unread.account(TENANT).held(), 0);
    assert!(left.collect().await.is_err(), "reset, and not ended");
}

/// The bytes that nobody took lay in the buffer TLS has, which takes them as if they had been
/// sent, and whatever such a client sent counted as life.
#[tokio::test(start_paused = true)]
async fn a_connection_that_takes_nothing_is_closed_whatever_its_client_sends() {
    let (runner, sandbox) = holding(&[("a", 8_000)]).await;
    let read = format!("{sandbox}/fs/read?path=/tmp/a");
    let mut client = Client::connect(&runner, 1 << 20).await;
    let taken = client.get(&read).await.expect("an answer").into_body();
    assert!(taken.collect().await.is_ok());

    client.deaf.store(true, Ordering::SeqCst);
    let began = tokio::time::Instant::now();
    while !client.served.is_finished() {
        assert!(began.elapsed() < IDLE_TIMEOUT * 3 / 2, "it is still open");
        tokio::spawn(client.get(&read));
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
    assert!(began.elapsed() > IDLE_TIMEOUT);
    assert_eq!(runner.unread.account(TENANT).held(), 0);
}

/// Only the body of an answer over HTTP/3 was timed, so one whose headers had no room was kept
/// for as long as its client liked.
#[tokio::test]
async fn an_answer_whose_headers_nobody_takes_is_given_up_over_http3() {
    let (runner, sandbox) = holding(&[("a", 1_000_000)]).await;
    let unread = runner.unread.account(TENANT);
    let listen = "127.0.0.1:0".parse().expect("an address");
    let server = bind_quic(listen, &certificates()).expect("an endpoint");
    let address = server.local_addr().expect("an address");
    let places = Arc::new(tokio::sync::Semaphore::new(1));
    tokio::spawn(serve_quic(server, runner, places, PerIp::new(1)));

    let mut endpoint = quinn::Endpoint::client(listen).expect("an endpoint");
    let tls = quinn::crypto::rustls::QuicClientConfig::try_from(client_tls(b"h3"));
    let mut config = quinn::ClientConfig::new(Arc::new(tls.expect("QUIC TLS")));
    let mut transport = quinn::TransportConfig::default();
    // Room for the settings the runner sends, and not for an answer's headers.
    transport.stream_receive_window(40_u32.into());
    transport.max_idle_timeout(None);
    transport.keep_alive_interval(Some(Duration::from_secs(10)));
    config.transport_config(Arc::new(transport));
    endpoint.set_default_client_config(config);
    let connection = endpoint.connect(address, "localhost").expect("connect");
    let quic = connection.await.expect("a handshake");
    let connection = h3_quinn::Connection::new(quic.clone());
    let (mut driver, mut requests) = h3::client::new(connection).await.expect("HTTP/3");
    tokio::spawn(async move { std::future::poll_fn(|context| driver.poll_close(context)).await });
    let path = format!("{sandbox}/fs/read?path=/tmp/a");
    let mut stream = requests
        .send_request(get(&path).body(()).expect("a request"))
        .await
        .expect("sent");
    stream.finish().await.expect("finished");

    while unread.held() == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The runner starts to send once a thread the test's clock does not move has read the file, so
    // that clock goes on in steps until the runner gives up. The connection is kept in use, or its own idle timeout would drop the answer.
    let (began, mut waited) = (std::time::Instant::now(), Duration::ZERO);
    while unread.held() > 0 {
        assert!(began.elapsed().as_secs() < 30, "it is still held");
        let heard = quic.stats().frame_rx.acks;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
        waited += Duration::from_secs(30);
        while quic.stats().frame_rx.acks == heard {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    assert!(waited >= ANSWER_STALL_TIMEOUT, "{waited:?}");
    assert_eq!(quic.close_reason(), None);
    assert!(stream.recv_response().await.is_err(), "it is reset");
}
