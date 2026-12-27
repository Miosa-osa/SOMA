//! An HTTP/3 request on which nothing moves for longer than its client's idle limit.

use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

use bytes::Bytes;

use crate::{
    clients::{client_tls, quic},
    files::sandbox,
    support::TOKEN,
};

/// QUIC's idle timer does not know of requests: the connection ended under a command that wrote
/// nothing, the client never had its answer, and the command ran on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_is_silent_past_the_clients_idle_limit_is_answered() {
    let (engine, address, id) = sandbox().await;
    let (release, gate) = mpsc::channel();
    *engine.file_gate.lock().expect("gate") = Some(gate);

    // Longer than the runner lets a connection be silent, and shorter than the request.
    let mut transport = quinn::TransportConfig::default();
    let limit = Duration::from_secs(7).try_into().expect("idle limit");
    transport.max_idle_timeout(Some(limit));
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(client_tls(&[b"h3"]));
    let mut config = quinn::ClientConfig::new(Arc::new(crypto.expect("QUIC TLS")));
    config.transport_config(Arc::new(transport));
    let (endpoint, _first) = quic(address).await;
    let connecting = endpoint.connect_with(config, address, "localhost");
    let connection = connecting.expect("connect").await.expect("QUIC handshake");
    let (_driver, mut sender) = h3::client::new(h3_quinn::Connection::new(connection))
        .await
        .expect("h3 handshake");
    let request = http::Request::post(format!("https://localhost/api/v1/sandboxes/{id}/fs/write"))
        .header(http::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(())
        .expect("request");
    let mut stream = sender.send_request(request).await.expect("send");
    let body = Bytes::from_static(br#"{"path":"/tmp/a","content_base64":"bmV3"}"#);
    stream.send_data(body).await.expect("body");
    stream.finish().await.expect("finish");

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(9)).await;
        release.send(()).expect("the save still waits");
    });
    let answer = stream.recv_response().await.expect("the answer");
    assert_eq!(answer.status(), 201);
}
