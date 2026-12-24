//! Forwarding a request about another host's sandbox to the runner that owns it (contract C2).
//!
//! A plain HTTP client may send everything to `run-us.miosa.ai`; the runner that receives a call
//! for a sandbox it does not hold passes it, unchanged, to the owner over the private network
//! and returns the owner's answer. The owner authenticates the forwarded request against its
//! own key table, exactly as if the client had called it directly, so forwarding grants
//! nothing: the forwarding runner is only a pipe. A request that arrived forwarded is never
//! forwarded again.
//!
//! A forward that fails before the request left this runner is answered `421`, and the client
//! goes to the owner itself. One that fails after the request was sent is reported as such, and
//! the service answers `421` for it only when asking twice does what asking once does: the owner
//! may have started what was asked, and a client told to go to the owner asks for it again.

use std::{
    collections::HashMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http2::SendRequest;
use hyper_util::rt::TokioIo;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

use crate::runner::{
    body::sent_whole,
    config::{ControlPlaneConfig, PeersConfig},
    control_plane::Client,
    limits::{Activity, IdleIo, TLS_HANDSHAKE_TIMEOUT},
    service::{Runner, RunnerRequest, RunnerResponse},
    transport::serve_http,
};

/// How long reaching a peer may take before it counts as unreachable.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// A forwarded body is relayed in chunks through a buffer this deep.
const RELAY_BUFFER: usize = 16;
/// The response headers a forwarded answer keeps.
const RELAYED_HEADERS: [&str; 7] = [
    // A download's name and length, so a relayed file arrives as the owner sent it.
    "content-disposition",
    "content-length",
    "content-type",
    "retry-after",
    "server-timing",
    "soma-runner-url",
    "x-miosa-soma-server-tti-us",
];

/// What became of one forwarded request.
pub enum Forwarded {
    /// The owner's answer.
    Answered(Box<RunnerResponse>),
    /// Nothing was sent: no such runner is configured, or it could not be reached. The owner
    /// has not seen the request, so the caller may send it there itself.
    NotSent,
    /// The request was sent and no answer came back, so the owner may or may not have acted.
    Unanswered,
}

/// The other runners of the region, by host tag.
pub struct Peers {
    peers: HashMap<char, Peer>,
}

struct Peer {
    client: Client,
    link: tokio::sync::Mutex<Option<SendRequest<Full<Bytes>>>>,
}

impl Peers {
    /// Builds a client for every configured peer; no connection is opened yet.
    ///
    /// # Errors
    ///
    /// Returns an invalid-data error for an unusable certificate, key, or peer address.
    pub fn new(config: &PeersConfig) -> io::Result<Self> {
        let mut peers = HashMap::new();
        for (tag, peer) in &config.runners {
            let link = ControlPlaneConfig {
                url: format!("https://{}", peer.address),
                server_name: peer.server_name.clone(),
                ca: config.ca.clone(),
                certificate: config.certificate.clone(),
                private_key: config.private_key.clone(),
            };
            peers.insert(
                *tag,
                Peer {
                    client: Client::with_alpn(&link, b"h2")?,
                    link: tokio::sync::Mutex::new(None),
                },
            );
        }
        Ok(Self { peers })
    }

    /// Passes `request` to the runner holding `tag` and says what became of it.
    pub async fn forward(&self, tag: char, request: &RunnerRequest) -> Forwarded {
        let Some(peer) = self.peers.get(&tag) else {
            return Forwarded::NotSent;
        };
        let Some(mut sender) = peer.sender().await else {
            return Forwarded::NotSent;
        };
        // The query is part of the request: a file read names its path there.
        let uri = match &request.query {
            Some(query) => format!("{}?{query}", request.path),
            None => request.path.clone(),
        };
        let mut outgoing = http::Request::builder()
            .method(request.method.clone())
            .uri(uri)
            .header(http::header::CONTENT_TYPE, "application/json");
        if let Some(authorization) = &request.authorization {
            outgoing = outgoing.header(http::header::AUTHORIZATION, authorization);
        }
        let Ok(outgoing) = outgoing.body(Full::new(request.body.clone())) else {
            return Forwarded::NotSent;
        };
        let Ok(response) = sender.send_request(outgoing).await else {
            // The link is gone; the next request reconnects. The link was live when the request
            // was handed to it, so the owner may have received it before the link broke.
            peer.link.lock().await.take();
            return Forwarded::Unanswered;
        };
        let status = response.status().as_u16();
        let headers = RELAYED_HEADERS
            .iter()
            .filter_map(|name| {
                let value = response.headers().get(*name)?.to_str().ok()?;
                Some((*name, value.to_owned()))
            })
            .collect();
        let (relay, stream) = tokio::sync::mpsc::channel(RELAY_BUFFER);
        let mut body = response.into_body();
        // Only an answer the owner ended cleanly is ended cleanly here: one that broke off is cut
        // short on this hop too, so the client sees the failure instead of a short body.
        let complete = Arc::new(AtomicBool::new(false));
        let ended = Arc::clone(&complete);
        tokio::spawn(async move {
            loop {
                match body.frame().await {
                    Some(Ok(frame)) => {
                        if let Ok(data) = frame.into_data()
                            && relay.send(data).await.is_err()
                        {
                            return;
                        }
                    }
                    Some(Err(_)) => return,
                    None => {
                        let whole = sent_whole(&body, http::Version::HTTP_2);
                        ended.store(whole, Ordering::Release);
                        return;
                    }
                }
            }
        });
        Forwarded::Answered(Box::new(RunnerResponse {
            status,
            headers,
            body: Vec::new(),
            stream: Some(stream),
            journal: None,
            tunnel: None,
            complete: Some(complete),
        }))
    }
}

impl Peer {
    /// A live link to the peer, opened on first use and reopened after it fails.
    async fn sender(&self) -> Option<SendRequest<Full<Bytes>>> {
        let mut link = self.link.lock().await;
        if let Some(sender) = link.as_ref()
            && !sender.is_closed()
        {
            return Some(sender.clone());
        }
        let sender = tokio::time::timeout(CONNECT_TIMEOUT, self.client.connect_h2())
            .await
            .ok()?
            .ok()?;
        *link = Some(sender.clone());
        Some(sender)
    }
}

/// Binds the private listener on which peers forward requests to this runner.
///
/// # Errors
///
/// Returns the bind failure or an unusable certificate, key, or CA.
pub async fn bind_private(
    config: &PeersConfig,
) -> io::Result<(tokio::net::TcpListener, tokio_rustls::TlsAcceptor)> {
    let invalid = |error: &dyn std::fmt::Display| {
        io::Error::new(io::ErrorKind::InvalidData, format!("peers TLS: {error}"))
    };
    let mut roots = rustls::RootCertStore::empty();
    for certificate in CertificateDer::pem_file_iter(&config.ca).map_err(|error| invalid(&error))? {
        roots
            .add(certificate.map_err(|error| invalid(&error))?)
            .map_err(|error| invalid(&error))?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::clone(&provider),
    )
    .build()
    .map_err(|error| invalid(&error))?;
    let chain = CertificateDer::pem_file_iter(&config.certificate)
        .map_err(|error| invalid(&error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| invalid(&error))?;
    let key = PrivateKeyDer::from_pem_file(&config.private_key).map_err(|error| invalid(&error))?;
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| invalid(&error))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)
        .map_err(|error| invalid(&error))?;
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    Ok((listener, tokio_rustls::TlsAcceptor::from(Arc::new(tls))))
}

/// Serves forwarded requests from peers until the listener fails.
pub async fn serve_private(
    listener: tokio::net::TcpListener,
    tls: tokio_rustls::TlsAcceptor,
    runner: Arc<Runner>,
) {
    loop {
        let Ok((stream, _peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let (tls, runner) = (tls.clone(), Arc::clone(&runner));
        tokio::spawn(async move {
            let Ok(Ok(stream)) =
                tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, tls.accept(stream)).await
            else {
                return;
            };
            let activity = Activity::new();
            serve_http(
                TokioIo::new(IdleIo::new(stream, &activity)),
                &activity,
                runner,
                None,
            )
            .await;
        });
    }
}
