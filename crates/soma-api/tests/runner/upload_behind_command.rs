//! Uploads that wait behind a command in their sandbox, and what shares their connection.

use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Frame};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls_pki_types::ServerName;

use crate::{
    clients::client_tls,
    files::sandbox,
    support::{TOKEN, eventually},
};

type Sender<B = Full<Bytes>> = hyper::client::conn::http2::SendRequest<B>;

/// A body handed over in pieces, each counted when the connection takes it.
struct Counted {
    left: Bytes,
    taken: Arc<AtomicUsize>,
}

impl Body for Counted {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.left.is_empty() {
            return Poll::Ready(None);
        }
        let length = self.left.len().min(256 * 1024);
        let piece = self.left.split_to(length);
        self.taken.fetch_add(length, Ordering::SeqCst);
        Poll::Ready(Some(Ok(Frame::data(piece))))
    }
}

async fn send<B>(mut sender: Sender<B>, method: &str, path: String, body: B) -> (u16, String)
where
    B: Body<Data = Bytes, Error = std::convert::Infallible> + Send + 'static,
{
    let request = http::Request::builder()
        .method(method)
        .uri(format!("https://localhost{path}"))
        .header(http::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(http::header::CONTENT_TYPE, "application/octet-stream")
        .body(body)
        .expect("request");
    let response = sender.send_request(request).await.expect("an answer");
    let status = response.status().as_u16();
    let body = response.into_body().collect().await.expect("its body");
    let body = String::from_utf8_lossy(&body.to_bytes()).into_owned();
    (status, body)
}

async fn connected<B>(address: std::net::SocketAddr) -> Sender<B>
where
    B: Body<Data = Bytes, Error = std::convert::Infallible> + Send + Unpin + 'static,
{
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_tls(&[b"h2"])));
    let tcp = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect");
    let tls = connector
        .connect(ServerName::try_from("localhost").expect("name"), tcp)
        .await
        .expect("TLS");
    let (sender, connection) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
            .await
            .expect("h2 handshake");
    tokio::spawn(connection);
    sender
}

/// Uploads wait for a sandbox that is busy for a write at or past `busy_from`, and what is unread of
/// their bodies takes all that their connection may have in flight.
async fn a_command_is_served_beside_waiting_uploads(busy_from: u64) {
    let (engine, address, id) = sandbox().await;
    *engine.busy_from.lock().expect("busy") = Some(busy_from);
    let sender = connected(address).await;

    // More than the runner takes from the connection before a transfer has reached the guest.
    let contents = Bytes::from(vec![b'x'; 48 * 1024 * 1024]);
    let uploads = ["a", "b", "c"].map(|name| {
        let path = format!("/api/v1/sandboxes/{id}/fs/raw?path=/tmp/{name}");
        tokio::spawn(send(
            sender.clone(),
            "PUT",
            path,
            Full::new(contents.clone()),
        ))
    });
    tokio::time::sleep(Duration::from_secs(8)).await;
    let path = format!("/api/v1/sandboxes/{id}/exec");
    let command = Bytes::from_static(br#"{"command":"true"}"#);
    let (status, body) = send(sender.clone(), "POST", path, Full::new(command)).await;
    assert_eq!(status, 200, "{body}");

    for upload in uploads {
        let answered = tokio::time::timeout(Duration::from_secs(30), upload).await;
        let (status, body) = answered.expect("no answer").expect("the upload");
        assert_eq!(status, 429, "{body}");
        assert!(body.contains(r#""code":"SANDBOX_BUSY""#), "{body}");
        assert!(body.contains(r#""retryable":true"#), "{body}");
    }
    // The answers did not wait for the turn that removing a sibling needs too.
    *engine.busy_from.lock().expect("busy") = None;
    eventually("the guest is left as it was", || {
        engine.files.lock().expect("files").is_empty()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploads_that_wait_to_begin_do_not_time_out_the_rest_of_their_connection() {
    a_command_is_served_beside_waiting_uploads(0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploads_that_wait_half_way_do_not_time_out_the_rest_of_their_connection() {
    a_command_is_served_beside_waiting_uploads(1).await;
}

/// Nothing of such an upload is left on its connection, so it waits as any other file call does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_that_has_arrived_waits_for_a_long_command() {
    // One that waits to begin, and one that waits half way, with the rest read meanwhile.
    for (busy_from, length) in [(0, 1024), (1, 6 * 1024 * 1024)] {
        let (engine, address, id) = sandbox().await;
        *engine.busy_from.lock().expect("busy") = Some(busy_from);
        let path = format!("/api/v1/sandboxes/{id}/fs/raw?path=/tmp/a");
        let contents = Bytes::from(vec![b'x'; length]);
        let upload = tokio::spawn(send(
            connected(address).await,
            "PUT",
            path,
            Full::new(contents),
        ));
        tokio::time::sleep(Duration::from_secs(18)).await;
        assert!(!upload.is_finished(), "{length} bytes were not waited for");
        *engine.busy_from.lock().expect("busy") = None;
        let (status, body) = upload.await.expect("the upload");
        assert_eq!(status, 201, "{body}");
    }
}

/// Every upload of a tenant is charged for what it holds, so many of them at once cost the service
/// no more than the tenant's share and a few pieces each, and all of them still arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_waiting_uploads_of_one_tenant_are_read_no_further_than_its_share() {
    const MIB: usize = 1024 * 1024;
    const UPLOADS: usize = 12;
    let (engine, address, id) = sandbox().await;
    *engine.busy_from.lock().expect("busy") = Some(0);
    let contents = Bytes::from((0..=250).cycle().take(40 * MIB).collect::<Vec<u8>>());
    let taken = Arc::new(AtomicUsize::new(0));
    let mut uploads = Vec::new();
    for upload in 0..UPLOADS {
        let path = format!("/api/v1/sandboxes/{id}/fs/raw?path=/tmp/{upload}");
        let body = Counted {
            left: contents.clone(),
            taken: Arc::clone(&taken),
        };
        let sender = connected(address).await;
        uploads.push(tokio::spawn(send(sender, "PUT", path, body)));
    }

    // Until the runner reads no further. It gives a waiting upload up after 15 seconds.
    let mut before = usize::MAX;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = taken.load(Ordering::SeqCst);
        if now == before {
            break;
        }
        before = now;
    }
    // Beside the share, each has its HTTP/2 stream flow-control window, what its client has
    // buffered to send, and buffered pieces in the runner.
    let stream_window =
        usize::try_from(soma_api::runner::limits::HTTP2_INITIAL_STREAM_WINDOW_BYTES)
            .expect("window fits usize");
    let most = 64 * MIB + UPLOADS * (stream_window + 3 * MIB);
    assert!(before <= most, "{} MiB were read", before / MIB);

    *engine.busy_from.lock().expect("busy") = None;
    for (upload, sent) in uploads.into_iter().enumerate() {
        let (status, body) = sent.await.expect("the upload");
        assert_eq!(status, 201, "{body}");
        let files = engine.files.lock().expect("files");
        let file = files.get(format!("/tmp/{upload}").as_bytes());
        assert!(file.is_some_and(|file| file[..] == contents[..]));
    }
}
