use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use bytes::{Bytes, BytesMut};
use h3::quic::SendStream as _;

use crate::runner::{
    body::{self, StreamedBody},
    limits::{
        BODY_READ_TIMEOUT, IDLE_TIMEOUT, MAX_CLIENT_STREAMS_PER_CONNECTION, MAX_HEADER_BYTES,
        MAX_STREAMS_PER_CONNECTION, MAX_STREAMS_WITHOUT_A_REQUEST, PerIp, Place,
        QUIC_CONNECTION_WINDOW_BYTES, QUIC_STREAM_WINDOW_BYTES, TLS_HANDSHAKE_TIMEOUT,
    },
    quic_connection,
    quic_request::{ClientLeft, SendStream},
    quic_stream,
    service::{BodyRoom, Runner, RunnerRequest, RunnerResponse},
    tls::CertificateStore,
    transport::{
        apply_headers, authorization, journaled::cut_short, payload_too_large, request_timeout,
        unkept,
    },
};

/// Binds the HTTP/3 endpoint on the public address.
///
/// # Errors
///
/// Returns the TLS configuration or UDP bind failure.
pub fn bind_quic(
    address: SocketAddr,
    certificates: &Arc<CertificateStore>,
) -> io::Result<quinn::Endpoint> {
    let tls = certificates.server_config(&[b"h3"], true)?;
    let crypto =
        quinn::crypto::rustls::QuicServerConfig::try_from(tls).map_err(io::Error::other)?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.max_concurrent_bidi_streams(MAX_STREAMS_PER_CONNECTION.into());
    transport.max_concurrent_uni_streams(MAX_CLIENT_STREAMS_PER_CONNECTION.into());
    // Nothing reads a datagram, so none is accepted to be kept.
    transport.datagram_receive_buffer_size(None);
    transport.stream_receive_window(QUIC_STREAM_WINDOW_BYTES.into());
    transport.receive_window(QUIC_CONNECTION_WINDOW_BYTES.into());
    transport.send_window(u64::from(QUIC_CONNECTION_WINDOW_BYTES));
    transport.max_idle_timeout(Some(IDLE_TIMEOUT.try_into().map_err(io::Error::other)?));
    server.transport_config(Arc::new(transport));
    quinn::Endpoint::server(server, address)
}

/// Serves HTTP/3 until the endpoint closes.
///
/// A connection takes its place under the same two caps as a TCP one, from the same counters,
/// but only once its client's address is proven. A first packet is one datagram whose source
/// anyone can write, so the cap per address does not bind it: counted on arrival, packets from
/// made-up addresses would hold every place the listener has until their handshakes timed out,
/// and with them every place a TCP connection needs. Such a packet is answered with a retry,
/// which costs this process nothing it keeps, and the place is taken when the client comes back
/// from the address it claimed.
pub async fn serve_quic(
    endpoint: quinn::Endpoint,
    runner: Arc<Runner>,
    connections: Arc<tokio::sync::Semaphore>,
    per_ip: Arc<PerIp>,
) {
    while let Some(incoming) = endpoint.accept().await {
        if !incoming.remote_address_validated() {
            // An unvalidated packet may always be answered with a retry; one that could not be
            // is refused as it is dropped.
            let _retried = incoming.retry();
            continue;
        }
        let Some(place) = Place::take(&connections, &per_ip, incoming.remote_address().ip()) else {
            incoming.refuse();
            continue;
        };
        let runner = Arc::clone(&runner);
        tokio::spawn(async move {
            let _place = place;
            // The handshake is bounded as a TCP connection's is, so a client that proved its
            // address and then went quiet does not keep its place for the idle timeout.
            let Ok(Ok(connection)) = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, incoming).await
            else {
                return;
            };
            let connection = quic_connection::Connection::new(connection);
            let last_accepted = connection.last_accepted();
            let Ok(mut connection) = h3::server::builder()
                .max_field_section_size(u64::from(MAX_HEADER_BYTES))
                .build::<_, Bytes>(connection)
                .await
            else {
                return;
            };
            let without_a_request = Arc::new(AtomicUsize::new(0));
            while let Ok(Some(mut resolver)) = connection.accept().await {
                if without_a_request.load(Ordering::Relaxed) >= MAX_STREAMS_WITHOUT_A_REQUEST {
                    // The client is told that this stream and those after it are not served, and
                    // `h3` refuses the later ones itself, without remembering them. What is
                    // already being served goes on, and the client closes the connection: closing
                    // it here would drop answers that have not reached the client yet.
                    let _told = connection.shutdown(0).await;
                    resolver
                        .frame_stream
                        .reset(h3::error::Code::H3_REQUEST_REJECTED.value());
                    continue;
                }
                let client_left = last_accepted.take();
                let runner = Arc::clone(&runner);
                let without_a_request = Arc::clone(&without_a_request);
                tokio::spawn(async move {
                    let received = Instant::now();
                    // Nobody's key has been looked at yet: `quic_stream` bounds how long the
                    // headers may take, and `quic_frames` how much of them may arrive.
                    match resolver.resolve_request().await {
                        Ok((request, stream)) => {
                            let served =
                                serve_h3_request(request, stream, client_left, received, &runner);
                            let _answered = served.await;
                        }
                        // Headers that were read whole and are too long, or are no request, have
                        // been answered or reset, and `h3` has forgotten the stream.
                        Err(
                            h3::error::StreamError::HeaderTooBig { .. }
                            | h3::error::StreamError::StreamError {
                                code: h3::error::Code::H3_MESSAGE_ERROR,
                                ..
                            },
                        ) => {}
                        Err(_) => {
                            without_a_request.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
    }
}

async fn serve_h3_request(
    request: http::Request<()>,
    stream: h3::server::RequestStream<quic_stream::BidiStream, Bytes>,
    client_left: ClientLeft,
    received: Instant,
    runner: &Runner,
) -> Result<(), h3::error::StreamError> {
    let (mut stream, mut incoming) = stream.split();
    let authorization = authorization(request.headers());
    let (method, path, key) = (
        request.method(),
        request.uri().path(),
        authorization.as_deref(),
    );
    // An upload is handed on as it arrives; every other body is read whole first.
    let mut room = None;
    let declared = request
        .headers()
        .get(http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<usize>().ok());
    let read = if let Some(limit) = runner.streamed_limit(method, path, key) {
        let (sender, streamed) = StreamedBody::channel();
        let declared = declared.and_then(|declared| u64::try_from(declared).ok());
        tokio::spawn(body::pump_h3(incoming, sender, limit, declared));
        Some(Ok((Bytes::new(), Some(streamed))))
    } else {
        let limit = runner.body_limit(method, path, key);
        if limit == 0 || declared == Some(0) {
            // Answered from its headers: a request the runner refuses whatever its body says,
            // or one that has no body. Nothing is read and nothing is held.
            Some(Ok((Bytes::new(), None)))
        } else if declared.is_some_and(|declared| declared > limit) {
            Some(Err(payload_too_large()))
        } else {
            // Room is taken as the body arrives, not for what the headers declare.
            let mut held = runner.body_room(key);
            let read = read_body(&mut incoming, limit, &mut held);
            match tokio::time::timeout(BODY_READ_TIMEOUT, read).await {
                // HTTP/3 frames a body without its `Content-Length`, so a body of another
                // length arrives whole. It is a malformed request (RFC 9114 section 4.1.2):
                // the stream is reset, and the runner never sees a body cut short as complete.
                Ok(Ok(Ok(body))) if declared.is_some_and(|declared| declared != body.len()) => {
                    stream.stop_stream(h3::error::Code::H3_MESSAGE_ERROR);
                    return Ok(());
                }
                Ok(Ok(body)) => {
                    room = Some(held);
                    Some(body.map(|body| (body, None)))
                }
                Ok(Err(error)) => {
                    // The body failed or stopped inside a frame: there is no request to answer.
                    stream.stop_stream(quic_stream::reset_code(&error));
                    return Err(error);
                }
                Err(_) => None,
            }
        }
    };
    let content_type = request
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let response = match read {
        Some(Ok((body, streamed))) => {
            let (parts, ()) = request.into_parts();
            let handled = runner.handle(RunnerRequest {
                method: parts.method,
                path: parts.uri.path().to_owned(),
                query: parts.uri.query().map(str::to_owned),
                authorization,
                body,
                received,
                forwarded: false,
                // HTTP/3 has no `Upgrade`; a tunnel needs HTTP/1.1.
                upgrade: false,
                content_type,
                streamed,
            });
            // As on TCP, a request nobody waits for any more is dropped, and what it began that
            // has to reach its end does so without it.
            tokio::select! {
                response = handled => response,
                () = client_left => return Ok(()),
            }
        }
        Some(Err(refused)) => refused,
        None => request_timeout(),
    };
    // The body's room in the budget is held for as long as the request held the body.
    drop(room);
    answer(&mut stream, response, runner).await
}

/// Sends the runner's answer, and journals the request once it is out.
async fn answer(
    stream: &mut h3::server::RequestStream<SendStream, Bytes>,
    mut response: RunnerResponse,
    runner: &Runner,
) -> Result<(), h3::error::StreamError> {
    let mut head = http::Response::new(());
    *head.status_mut() = http::StatusCode::from_u16(response.status)
        .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
    apply_headers(head.headers_mut(), &response.headers);
    let entry = response.journal.take();
    let body = Bytes::from(std::mem::take(&mut response.body));
    let mut rest = response.stream.take();
    let complete = response.complete.take();
    let sent = async {
        stream.send_response(head).await?;
        if !body.is_empty() || rest.is_none() {
            stream.send_data(body).await?;
        }
        if let Some(rest) = rest.as_mut() {
            while let Some(chunk) = rest.recv().await {
                stream.send_data(chunk).await?;
            }
        }
        // A stream its producer cut short is reset rather than finished, as on TCP.
        if cut_short(complete.as_ref()) {
            stream.stop_stream(h3::error::Code::H3_INTERNAL_ERROR);
            return Ok(());
        }
        stream.finish().await
    }
    .await;
    // Journaled once the answer is out, or once sending it failed: as on TCP, the request was
    // served either way.
    if let Some(entry) = entry {
        runner.journal().record(entry);
    }
    sent
}

/// Reads a request body up to the cap, charging `room` for each piece as it arrives; a body that
/// is too long, or that there is no room for, is answered, not read to the end.
async fn read_body(
    stream: &mut h3::server::RequestStream<quic_stream::RecvStream, Bytes>,
    limit: usize,
    room: &mut BodyRoom,
) -> Result<Result<Bytes, RunnerResponse>, h3::error::StreamError> {
    let mut body = BytesMut::new();
    // The end is the client's, not an empty or unfinished frame's: see `body::h3_data`.
    while let Some(chunk) = body::h3_data(stream).await? {
        if let Err(why) = room.keep(&mut body, &chunk, limit) {
            return Ok(Err(unkept(why)));
        }
    }
    Ok(Ok(body.freeze()))
}
