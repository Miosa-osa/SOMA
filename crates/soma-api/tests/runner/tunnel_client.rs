//! A client of the public runner's tunnel route: the HTTP/1.1 upgrade over TLS, by hand.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use rustls_pki_types::ServerName;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
};
use tokio_rustls::client::TlsStream;

use crate::clients::client_tls;

/// What the fake guest says first.
pub(crate) const BANNER: &str = "guest port 9223 ready\n";

async fn tls(address: SocketAddr, alpn: &[&[u8]]) -> TlsStream<TcpStream> {
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_tls(alpn)));
    let tcp = TcpStream::connect(address).await.expect("connect");
    connector
        .connect(ServerName::try_from("localhost").expect("name"), tcp)
        .await
        .expect("TLS")
}

pub(crate) fn upgrade_request(id: &str, port: &str, token: Option<&str>) -> String {
    let authorization = token.map_or_else(String::new, |token| {
        format!("authorization: Bearer {token}\r\n")
    });
    format!(
        "GET /api/v1/sandboxes/{id}/tunnel/{port} HTTP/1.1\r\nhost: localhost\r\n{authorization}connection: Upgrade\r\nupgrade: soma-tunnel\r\n\r\n"
    )
}

/// Sends `request` on a fresh HTTP/1.1 connection and returns it with the head and what trailed.
pub(crate) async fn open(
    address: SocketAddr,
    request: &str,
) -> (TlsStream<TcpStream>, String, Vec<u8>) {
    let mut stream = tls(address, &[b"http/1.1"]).await;
    stream.write_all(request.as_bytes()).await.expect("request");
    let mut seen = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        if let Some(end) = seen.windows(4).position(|window| window == b"\r\n\r\n") {
            let rest = seen.split_off(end + 4);
            return (stream, String::from_utf8(seen).expect("ASCII head"), rest);
        }
        let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .expect("a head in time")
            .expect("read");
        assert!(read > 0, "closed before a head: {seen:?}");
        seen.extend_from_slice(&chunk[..read]);
    }
}

pub(crate) async fn read_exactly(
    stream: &mut TlsStream<TcpStream>,
    mut have: Vec<u8>,
    want: usize,
) -> Vec<u8> {
    let mut chunk = [0_u8; 4096];
    while have.len() < want {
        let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .expect("bytes in time")
            .expect("read");
        assert!(read > 0, "ended at {} of {want}", have.len());
        have.extend_from_slice(&chunk[..read]);
    }
    have
}

pub(crate) fn status(head: &str) -> &str {
    head.split(' ').nth(1).expect("status")
}
