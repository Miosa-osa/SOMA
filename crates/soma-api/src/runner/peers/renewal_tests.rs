//! A renewed certificate of a private link, without a restart.

use std::{fs, path::Path, sync::Arc};

use rustls_pki_types::{CertificateDer, pem::PemObject};

use crate::runner::{
    config::{ControlPlaneConfig, PeersConfig},
    control_plane::Client,
    journal::tests::scratch,
    peers::bind_private,
    tls::CertificateStore,
};

/// Both ends of a private link present what their store has in service when it is made. The link to
/// the control plane is made by the same client.
#[tokio::test]
async fn a_new_link_is_made_with_the_renewed_certificate() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runner");
    let directory = scratch("renewal");
    let install = |name: &str, from: &str| {
        for part in ["", "-key"] {
            let to = directory.join(format!("{name}{part}.pem"));
            fs::copy(fixtures.join(format!("{from}{part}.pem")), to).expect("copied");
        }
    };
    let store = |name: &str| {
        install(name, "peer");
        let key = directory.join(format!("{name}-key.pem"));
        let loaded = CertificateStore::load(directory.join(format!("{name}.pem")), key);
        Arc::new(loaded.expect("loaded"))
    };
    let of = |name: &str| {
        CertificateDer::from_pem_file(fixtures.join(format!("{name}.pem"))).expect("certificate")
    };
    let server = store("server");
    let client = store("client");

    let config: PeersConfig = serde_json::from_value(serde_json::json!({
        "listen": "127.0.0.1:0",
        "ca": fixtures.join("ca.pem"),
        "certificate": directory.join("server.pem"),
        "private_key": directory.join("server-key.pem"),
        "runners": {},
    }))
    .expect("peers");
    let (listener, acceptor) = bind_private(&config, &server).await.expect("bound");
    let link = ControlPlaneConfig {
        url: format!("https://{}", listener.local_addr().expect("address")),
        server_name: Some("localhost".to_owned()),
        ca: config.ca,
        certificate: directory.join("client.pem"),
        private_key: directory.join("client-key.pem"),
    };
    let dialer = Client::with_alpn(&link, &client, b"h2").expect("client");
    let presented = async || {
        let accepted = async {
            let (stream, _) = listener.accept().await.expect("accepted");
            acceptor.accept(stream).await.expect("the client's TLS")
        };
        let (near, far) = tokio::join!(dialer.tls(), accepted);
        let near = near.expect("the server's TLS");
        let first = |certificates: Option<&[CertificateDer<'static>]>| {
            certificates.expect("a certificate")[0].clone()
        };
        (
            first(near.get_ref().1.peer_certificates()),
            first(far.get_ref().1.peer_certificates()),
        )
    };
    assert_eq!(presented().await, (of("peer"), of("peer")));

    install("server", "server");
    install("client", "client");
    assert!(server.reload_if_changed().expect("readable"));
    assert!(client.reload_if_changed().expect("readable"));

    assert_eq!(presented().await, (of("server"), of("client")));
    fs::remove_dir_all(directory).expect("removed");
}
