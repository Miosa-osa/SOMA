//! Forwarding a request about another host's sandbox to the runner that owns it (contract C2).
//!
//! A plain HTTP client may send everything to `run-us.miosa.ai`; the runner that receives a call
//! for a sandbox it does not hold passes it, unchanged, to the owner over the private network
//! and returns the owner's answer. The owner authenticates the forwarded request against its
//! own key table, exactly as if the client had called it directly, so forwarding grants
//! nothing: the forwarding runner is only a pipe. A request that arrived forwarded is never
//! forwarded again.
//!
//! Each call has a link to the owner of its own while it lasts. Calls that shared one shared its
//! end: `h2` closes a connection for good over what one stream leaves unread or what arrives after
//! streams were reset, and every other tenant's call on it was cut. A link is used again only after
//! an answer that was passed on whole, which leaves nothing unread and nothing in flight.
//!
//! A forward that fails before the request left this runner is answered `421`, and the client
//! goes to the owner itself. One that fails after the request was sent is reported as such, and
//! the service answers `421` for it only when asking twice does what asking once does: the owner
//! may have started what was asked, and a client told to go to the owner asks for it again.

use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use http_body_util::Full;
use hyper::client::conn::http2::SendRequest;
use hyper_util::rt::TokioIo;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

use crate::runner::{
    config::{ControlPlaneConfig, PeersConfig},
    control_plane::Client,
    limits::{Activity, IdleIo, PEER_CALLS, STREAM_STALL_TIMEOUT, TLS_HANDSHAKE_TIMEOUT},
    service::{Runner, RunnerRequest, RunnerResponse},
    transport::serve_http,
};

mod relay;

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
    /// How long an answer waits for its reader: see [`relay::relay`].
    stall: Duration,
}

struct Peer {
    client: Client,
    idle: Idle,
    /// A place for each call this peer is sent at once.
    places: Arc<tokio::sync::Semaphore>,
}

type Link = SendRequest<Full<Bytes>>;

/// The links to one peer that carry no call.
#[derive(Clone, Default)]
struct Idle(Arc<Mutex<Vec<Link>>>);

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
                    idle: Idle::default(),
                    places: Arc::new(tokio::sync::Semaphore::new(PEER_CALLS)),
                },
            );
        }
        Ok(Self {
            peers,
            stall: STREAM_STALL_TIMEOUT,
        })
    }

    /// Passes `request` to the runner holding `tag` and says what became of it.
    pub async fn forward(&self, tag: char, request: &RunnerRequest) -> Forwarded {
        let Some(peer) = self.peers.get(&tag) else {
            return Forwarded::NotSent;
        };
        let Ok(place) = Arc::clone(&peer.places).acquire_owned().await else {
            return Forwarded::NotSent;
        };
        let Some(mut link) = peer.link().await else {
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
        let Ok(response) = link.send_request(outgoing).await else {
            // The link is gone, and whatever ended it may have ended the idle ones too: the next
            // request reconnects. The link was live when the request was handed to it, so the
            // owner may have received it before the link broke.
            peer.idle.clear();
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
        let (sender, stream) = tokio::sync::mpsc::channel(RELAY_BUFFER);
        let body = response.into_body();
        // Only an answer the owner ended cleanly is ended cleanly here: one that broke off is cut
        // short on this hop too, so the client sees the failure instead of a short body.
        let complete = Arc::new(AtomicBool::new(false));
        let ended = Arc::clone(&complete);
        let (stall, idle) = (self.stall, peer.idle.clone());
        tokio::spawn(async move {
            let _place = place;
            if relay::relay(body, &sender, stall).await {
                idle.put(link);
                ended.store(true, Ordering::Release);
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
    /// A live link that carries no call: an idle one, or a new one.
    async fn link(&self) -> Option<Link> {
        if let Some(link) = self.idle.take() {
            return Some(link);
        }
        tokio::time::timeout(CONNECT_TIMEOUT, self.client.connect_h2())
            .await
            .ok()?
            .ok()
    }
}

impl Idle {
    /// The link used last, so the ones a burst opened go unused and the owner closes them.
    fn take(&self) -> Option<Link> {
        let mut links = self.lock();
        std::iter::from_fn(|| links.pop()).find(|link| !link.is_closed())
    }

    fn put(&self, link: Link) {
        let mut links = self.lock();
        links.retain(|link| !link.is_closed());
        links.push(link);
    }

    fn clear(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Link>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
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
