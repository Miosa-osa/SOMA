//! A renewed certificate of the private listener reaches the peers without a restart.

use std::{fs, sync::Arc};

use rustls_pki_types::{CertificateDer, ServerName};

use crate::{
    clients::client_tls,
    control_plane::start_control_plane,
    facade::{Engine, opener},
    forwarding::ReservedPorts,
    support::{chain, config, fixtures, scratch, start_runner},
};

async fn presented(port: u16) -> CertificateDer<'static> {
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client_tls(&[b"h2"])));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    // The listener shows its certificate before it asks for one, which this client has not.
    let tls = connector
        .connect(ServerName::try_from("localhost").expect("name"), tcp)
        .await
        .expect("TLS");
    tls.get_ref().1.peer_certificates().expect("certificates")[0].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_private_listener_presents_a_renewed_certificate() {
    let (control_plane, _state) = start_control_plane().await;
    let directory = scratch("renewal");
    let (certificate, key) = (directory.join("c.pem"), directory.join("k.pem"));
    let install = |name: &str| {
        fs::copy(fixtures().join(format!("{name}.pem")), &certificate).expect("certificate");
        fs::copy(fixtures().join(format!("{name}-key.pem")), &key).expect("key");
    };
    install("peer");
    let reserved = ReservedPorts::take();
    let port = reserved.ports[0];
    let mut config = config(control_plane, &directory, 900);
    config.peers = Some(
        serde_json::from_value(serde_json::json!({
            "listen": format!("127.0.0.1:{port}"),
            "ca": fixtures().join("ca.pem"),
            "certificate": certificate,
            "private_key": key,
            "runners": {},
        }))
        .expect("peers"),
    );
    drop(reserved);
    let _runner = start_runner(config, opener(&Arc::new(Engine::default()))).await;
    assert_eq!(presented(port).await, chain("peer.pem")[0]);

    install("server");
    let renewed = chain("server.pem")[0].clone();
    // The files are looked at every five seconds.
    for _ in 0..100 {
        if presented(port).await == renewed {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the renewed certificate was never presented");
}
