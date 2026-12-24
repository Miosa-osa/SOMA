//! The time an HTTP/3 request's headers have to arrive in, over QUIC on loopback.

use std::{path::Path, sync::Arc, time::Duration};

use rustls::pki_types::{CertificateDer, pem::PemObject};

use super::flow_tests::{Engine, runner};
use crate::runner::{
    limits::{HEADER_READ_TIMEOUT, PerIp},
    quic::{bind_quic, serve_quic},
    tls::CertificateStore,
};

/// A stream that is dropped is finished, and a client reads that as an answer with nothing in it.
#[tokio::test]
async fn a_request_whose_headers_do_not_arrive_in_time_is_reset() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runner");
    let store =
        CertificateStore::load(fixtures.join("server.pem"), fixtures.join("server-key.pem"))
            .expect("certificates");
    let loopback = "127.0.0.1:0".parse().expect("address");
    let listener = bind_quic(loopback, &Arc::new(store)).expect("bound");
    let address = listener.local_addr().expect("address");
    tokio::spawn(serve_quic(
        listener,
        Arc::new(runner(&Arc::new(Engine::default()), r#""*""#, "null")),
        Arc::new(tokio::sync::Semaphore::new(1)),
        PerIp::new(1),
    ));

    let mut roots = rustls::RootCertStore::empty();
    for certificate in CertificateDer::pem_file_iter(fixtures.join("ca.pem")).expect("ca") {
        roots.add(certificate.expect("ca")).expect("root");
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls).expect("QUIC TLS");
    let mut client = quinn::ClientConfig::new(Arc::new(crypto));
    // The runner's own idle time is what counts here, not this client's.
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(None);
    client.transport_config(Arc::new(transport));
    let endpoint = quinn::Endpoint::client(loopback).expect("endpoint");
    let connecting = endpoint.connect_with(client, address, "localhost");
    let connection = connecting.expect("connect").await.expect("handshake");
    let (mut send, mut recv) = connection.open_bi().await.expect("stream");
    // A whole frame of a type nobody knows, and no headers.
    send.write_all(&[0x21, 1, 0]).await.expect("a frame");
    tokio::time::sleep(Duration::from_millis(300)).await;

    tokio::time::pause();
    tokio::time::advance(HEADER_READ_TIMEOUT).await;
    tokio::time::resume();
    let answer = tokio::time::timeout(Duration::from_secs(10), recv.read_to_end(1024))
        .await
        .expect("the runner gives the request up");
    let incomplete = quinn::VarInt::from_u32(0x10d);
    assert_eq!(
        answer,
        Err(quinn::ReadToEndError::Read(quinn::ReadError::Reset(
            incomplete
        )))
    );
}
