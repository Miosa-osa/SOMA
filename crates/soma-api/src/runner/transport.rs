use std::{
    convert::Infallible,
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::Bytes;
use hyper::body::Incoming;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::conn::auto,
};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::runner::{
    body::{self, StreamedBody},
    journal::Journal,
    limits::{
        Activity, BODY_READ_TIMEOUT, HEADER_READ_TIMEOUT, HTTP2_INITIAL_CONNECTION_WINDOW_BYTES,
        HTTP2_INITIAL_STREAM_WINDOW_BYTES, HTTP2_MAX_FRAME_BYTES, HTTP2_MAX_SEND_BUF_BYTES,
        IDLE_CHECK, IDLE_TIMEOUT, IdleIo, MAX_HEADER_BYTES, MAX_HTTP1_BUFFER_BYTES,
        MAX_STREAMS_PER_CONNECTION, PerIp, Place, TLS_HANDSHAKE_TIMEOUT,
    },
    service::{Intake, Runner, RunnerRequest, RunnerResponse, TunnelHandoff},
    tls::CertificateStore,
};
use crate::tunnel;

mod early;
pub(crate) mod journaled;
mod stall;

pub(crate) use early::{payload_too_large, request_timeout, unkept};
pub use journaled::JournaledBody;
use stall::{Streams, unless_stalled};

const CONTENT_TYPE: &str = "application/json; charset=utf-8";

/// Serves TLS over TCP, negotiating HTTP/2 or HTTP/1.1, until the listener fails.
pub async fn serve_tcp(
    listener: tokio::net::TcpListener,
    certificates: Arc<CertificateStore>,
    runner: Arc<Runner>,
    connections: Arc<tokio::sync::Semaphore>,
    per_ip: Arc<PerIp>,
) {
    let tls = match certificates.server_config(&[b"h2", b"http/1.1"], false) {
        Ok(config) => tokio_rustls::TlsAcceptor::from(Arc::new(config)),
        Err(error) => {
            eprintln!("soma-api: runner TCP listener could not start: {error}");
            return;
        }
    };
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                // Running out of descriptors is transient; anything else is logged the same way
                // and retried after a pause rather than ending the listener.
                eprintln!("soma-api: runner accept failed: {error}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let Some(place) = Place::take(&connections, &per_ip, peer.ip()) else {
            continue;
        };
        let (tls, runner) = (tls.clone(), Arc::clone(&runner));
        tokio::spawn(async move {
            if stream.set_nodelay(true).is_err() {
                return;
            }
            serve_tls(stream, &tls, runner, Some(place)).await;
        });
    }
}

/// Serves HTTP/1.1 or HTTP/2 over TLS on one new connection until it closes or goes idle.
///
/// An idle connection is shut down gracefully: requests in flight (a long command, say) still
/// finish, and no new one is accepted. One whose socket has taken nothing of what is being
/// written to it for as long is closed at once, whatever its client sends meanwhile: nobody is
/// left to finish anything for. So the socket is what is watched, below TLS, which takes bytes
/// into a buffer of its own that the client may never let go of.
///
/// `place` is the connection's place under the public listener's caps. A connection without one
/// is on the private listener: its requests come from other runners and are never forwarded
/// again.
pub(crate) async fn serve_tls<S>(
    stream: S,
    tls: &tokio_rustls::TlsAcceptor,
    runner: Arc<Runner>,
    place: Option<Arc<Place>>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let activity = Activity::new();
    let accepting = tls.accept(IdleIo::new(stream, &activity));
    let Ok(Ok(stream)) = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, accepting).await else {
        return;
    };
    // On HTTP/1.1 the connection itself sends its answers, one after the other.
    let connection = serve_http(TokioIo::new(stream), &activity, runner, place);
    unless_stalled(connection).await;
}

async fn serve_http<I>(io: I, activity: &Activity, runner: Arc<Runner>, place: Option<Arc<Place>>)
where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let service = hyper::service::service_fn(move |request: http::Request<Incoming>| {
        let (runner, place) = (Arc::clone(&runner), place.clone());
        async move { Ok::<_, Infallible>(respond(&runner, request, place).await) }
    });
    let mut builder = auto::Builder::new(Streams);
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_READ_TIMEOUT)
        // Written from the one buffer that `max_buf_size` bounds, not from a list of answers.
        .writev(false)
        .max_buf_size(MAX_HTTP1_BUFFER_BYTES);
    // Explicit 16 MiB / 32 MiB initial windows instead of hyper's `adaptive_window(true)`, which
    // resets initial windows to 64 KiB and stalls first-RTT WAN uploads.
    builder
        .http2()
        .timer(TokioTimer::new())
        .max_concurrent_streams(MAX_STREAMS_PER_CONNECTION)
        .max_header_list_size(MAX_HEADER_BYTES)
        .initial_stream_window_size(HTTP2_INITIAL_STREAM_WINDOW_BYTES)
        .initial_connection_window_size(HTTP2_INITIAL_CONNECTION_WINDOW_BYTES)
        .max_frame_size(HTTP2_MAX_FRAME_BYTES)
        .max_send_buf_size(HTTP2_MAX_SEND_BUF_BYTES);
    let connection = builder.serve_connection_with_upgrades(io, service);
    tokio::pin!(connection);
    let mut check = tokio::time::interval(IDLE_CHECK);
    let mut ending = false;
    loop {
        tokio::select! {
            _closed = connection.as_mut() => return,
            _tick = check.tick() => {
                if activity.blocked_for() >= IDLE_TIMEOUT {
                    return;
                }
                if activity.idle_for() >= IDLE_TIMEOUT && !std::mem::replace(&mut ending, true) {
                    connection.as_mut().graceful_shutdown();
                }
            }
        }
    }
}

async fn respond(
    runner: &Runner,
    mut request: http::Request<Incoming>,
    place: Option<Arc<Place>>,
) -> http::Response<JournaledBody> {
    let received = Instant::now();
    let forwarded = place.is_none();
    // A tunnel is HTTP/1.1 only: HTTP/2 has no `Upgrade`, so such a request is answered `426`.
    let upgrade = request.version() == http::Version::HTTP_11
        && tunnel::asks_for_upgrade(
            header_text(request.headers(), http::header::CONNECTION),
            header_text(request.headers(), http::header::UPGRADE),
        );
    let on_upgrade = upgrade.then(|| hyper::upgrade::on(&mut request));
    let (parts, body) = request.into_parts();
    let authorization = authorization(&parts.headers);
    let (path, key) = (parts.uri.path(), authorization.as_deref());
    // An upload is handed on as it arrives; every other body is read whole first.
    let mut room = None;
    let (body, streamed) = match runner.intake(&parts.method, path, key) {
        // Refused, or a health check: the body is not read, and nothing is held.
        Intake::Answered(response) => return encode_hyper(*response, None),
        Intake::Streamed { limit, room } => {
            let (sender, streamed) = StreamedBody::channel();
            tokio::spawn(body::pump_hyper(body, parts.version, sender, limit, room));
            (Bytes::new(), Some(streamed))
        }
        Intake::Whole {
            limit,
            room: mut held,
        } => {
            let declared = hyper::body::Body::size_hint(&body);
            if declared.upper() == Some(0) {
                (Bytes::new(), None)
            } else if declared.lower() > limit as u64 {
                return encode_hyper(payload_too_large(), None);
            } else {
                // Room is taken as the body arrives, not for what the headers declare.
                let read = early::read_whole(body, parts.version, limit, &mut held);
                match tokio::time::timeout(BODY_READ_TIMEOUT, read).await {
                    Ok(Ok(collected)) => {
                        room = Some(held);
                        (collected, None)
                    }
                    Ok(Err(refused)) => return encode_hyper(*refused, None),
                    Err(_) => return encode_hyper(request_timeout(), None),
                }
            }
        }
    };
    let header = |name| header_text(&parts.headers, name).map(str::to_owned);
    let mut response = runner
        .handle(RunnerRequest {
            method: parts.method,
            path: parts.uri.path().to_owned(),
            query: parts.uri.query().map(str::to_owned),
            authorization,
            body,
            received,
            forwarded,
            upgrade,
            content_type: header(http::header::CONTENT_TYPE),
            content_encoding: header(http::header::CONTENT_ENCODING),
            accept_encoding: header(http::header::ACCEPT_ENCODING),
            streamed,
        })
        .await;
    // The body's room in the budget is held for as long as the request held the body.
    drop(room);
    if let (Some(handoff), Some(on_upgrade)) = (response.tunnel.take(), on_upgrade) {
        return switch_protocols(handoff, on_upgrade, place);
    }
    encode_hyper(response, Some(runner.journal()))
}

fn header_text(headers: &http::HeaderMap, name: http::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Answers `101` and pumps the guest connection over the upgraded one once hyper hands it over.
///
/// The pump holds the tunnel's place in the table until it ends, whichever side ends it, and
/// with it the connection's place under the listener's caps: hyper hands the connection over and
/// its own task ends, but the connection is still open and still counts.
fn switch_protocols(
    handoff: TunnelHandoff,
    on_upgrade: hyper::upgrade::OnUpgrade,
    place: Option<Arc<Place>>,
) -> http::Response<JournaledBody> {
    tokio::spawn(async move {
        let _place = place;
        if let Ok(upgraded) = on_upgrade.await {
            handoff.run(TokioIo::new(upgraded)).await;
        }
    });
    let mut response = http::Response::new(JournaledBody::default());
    *response.status_mut() = http::StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(
        http::header::CONNECTION,
        http::HeaderValue::from_static("upgrade"),
    );
    headers.insert(
        http::header::UPGRADE,
        http::HeaderValue::from_static(tunnel::UPGRADE_TOKEN),
    );
    response
}

fn encode_hyper(
    mut response: RunnerResponse,
    journal: Option<&Journal>,
) -> http::Response<JournaledBody> {
    let after = journal.and_then(|journal| {
        response
            .journal
            .take()
            .map(|entry| (journal.clone(), entry))
    });
    let mut built = http::Response::new(JournaledBody::new(&mut response, after));
    *built.status_mut() = http::StatusCode::from_u16(response.status)
        .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
    apply_headers(built.headers_mut(), &response.headers);
    built
}

pub(crate) fn apply_headers(headers: &mut http::HeaderMap, extra: &[(&'static str, String)]) {
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static(CONTENT_TYPE),
    );
    headers.insert(
        http::header::CACHE_CONTROL,
        http::HeaderValue::from_static("no-store"),
    );
    for (name, value) in extra {
        if let Ok(value) = http::HeaderValue::from_str(value) {
            headers.insert(*name, value);
        }
    }
}

pub(crate) fn authorization(headers: &http::HeaderMap) -> Option<String> {
    headers
        .get(http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}
