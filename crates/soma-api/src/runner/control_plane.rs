use std::{io, sync::Arc};

use bytes::Bytes;
use http_body_util::Full;
use hyper::client::conn::{http1::SendRequest, http2};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use rustls::RootCertStore;
use rustls_pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio_rustls::TlsConnector;

use crate::runner::{
    config::{ControlPlaneConfig, control_plane_authority},
    limits::{HTTP2_MAX_FRAME_BYTES, PEER_CONNECTION_WINDOW_BYTES, PEER_STREAM_WINDOW_BYTES},
    tls::CertificateStore,
};

/// The version of the runner's protocol with the control plane: the key feed it reads and the
/// journal it ships.
///
/// Every request this client builds names it in [`RUNNER_PROTOCOL_HEADER`], so the control plane
/// knows which runner it is serving before it answers. The control plane may be newer than a
/// runner and must keep serving every version still installed on a host; a runner skips and logs
/// a feed event it does not know, so new event kinds are additive.
///
/// Version 2 is the first that reads `scopes` on `key_upsert` and enforces them on every route,
/// and that confines a project-scoped key to its projects (ADRs 0088 and 0089). A control plane
/// that sees version 1 is serving a runner on which every fed key can use every route.
///
/// Version 3 is the first that journals `pause`, `resume` and `resize` (ADR 0119). A runner writes
/// those lines only while the control plane states version 3 or later in the same header of its
/// feed response, so that one that does not know them never receives them.
pub const RUNNER_PROTOCOL_VERSION: u16 = 3;

/// The header that carries [`RUNNER_PROTOCOL_VERSION`] in a request, and the control plane's own
/// version in its feed response.
pub const RUNNER_PROTOCOL_HEADER: &str = "soma-runner-protocol";

/// How often an idle runner-to-runner link proves it is alive, and how long it may take.
const PEER_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(10);

/// The longest a connect may take, from the first SYN to the end of the HTTP handshake.
///
/// A peer that accepts and then says nothing would otherwise hold the caller for as long as the
/// kernel keeps the socket, which is the whole life of a feed or shipper task.
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// The longest the control plane may take to answer one request with its response head.
pub const RESPONSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The runner's mTLS client to the control plane's private endpoints.
///
/// Both the key feed and the journal shipper use it. Each opens its own HTTP/1.1 connection and
/// keeps it: the feed holds one response open for its whole life, and the shipper's posts are
/// sequential, so neither gains anything from multiplexing.
pub struct Client {
    connector: TlsConnector,
    host: String,
    port: u16,
    server_name: ServerName<'static>,
    authority: String,
}

impl Client {
    /// Loads the fleet CA. Every connection is made with the client certificate `certificate` has
    /// in service then.
    ///
    /// # Errors
    ///
    /// Returns an invalid-data error for an unreadable or unusable CA or URL.
    pub fn new(
        config: &ControlPlaneConfig,
        certificate: &Arc<CertificateStore>,
    ) -> io::Result<Self> {
        Self::with_alpn(config, certificate, b"http/1.1")
    }

    /// The same client offering one application protocol, `h2` for runner-to-runner links.
    ///
    /// # Errors
    ///
    /// Returns an invalid-data error for an unreadable or unusable CA or URL.
    pub fn with_alpn(
        config: &ControlPlaneConfig,
        certificate: &Arc<CertificateStore>,
        alpn: &[u8],
    ) -> io::Result<Self> {
        let (host, port) = control_plane_authority(&config.url)?;
        let mut roots = RootCertStore::empty();
        for certificate in
            CertificateDer::pem_file_iter(&config.ca).map_err(|error| pem_error(&error))?
        {
            roots
                .add(certificate.map_err(|error| pem_error(&error))?)
                .map_err(|error| tls_error(&error))?;
        }
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|error| tls_error(&error))?
        .with_root_certificates(roots)
        .with_client_cert_resolver(certificate.resolver());
        tls.alpn_protocols = vec![alpn.to_vec()];
        let name = config.server_name.clone().unwrap_or_else(|| host.clone());
        let server_name = ServerName::try_from(name)
            .map_err(|_| invalid("control_plane.server_name is not a valid TLS name"))?;
        let authority = if port == 443 {
            host.clone()
        } else {
            format!("{host}:{port}")
        };
        Ok(Self {
            connector: TlsConnector::from(Arc::new(tls)),
            host,
            port,
            server_name,
            authority,
        })
    }

    /// Opens one mTLS HTTP/1.1 connection and returns its request handle.
    ///
    /// # Errors
    ///
    /// Returns the connect, TLS, or HTTP handshake failure.
    pub async fn connect(&self) -> io::Result<SendRequest<Full<Bytes>>> {
        within(CONNECT_TIMEOUT, "connecting", async {
            let tls = self.tls().await?;
            let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
                .await
                .map_err(io::Error::other)?;
            tokio::spawn(async move {
                // The connection ends when either side closes it; the request handle then
                // reports the failure to whichever task was using it, and that task reconnects.
                let _ended = connection.await;
            });
            Ok(sender)
        })
        .await
    }

    /// One TCP connection to the control plane with TLS established on it.
    pub(in crate::runner) async fn tls(
        &self,
    ) -> io::Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
        let tcp = tokio::net::TcpStream::connect((self.host.as_str(), self.port)).await?;
        tcp.set_nodelay(true)?;
        self.connector.connect(self.server_name.clone(), tcp).await
    }

    /// Sends one request and waits for its response head, for no longer than
    /// [`RESPONSE_TIMEOUT`].
    ///
    /// The body is the caller's to read under its own bound. A link that accepted the request
    /// and never answers is an error here, so the caller's reconnect loop runs instead of
    /// waiting on it for ever.
    ///
    /// # Errors
    ///
    /// Returns the send failure, or a timed-out error when no response head arrived in time.
    pub async fn send(
        sender: &mut SendRequest<Full<Bytes>>,
        request: http::Request<Full<Bytes>>,
    ) -> io::Result<http::Response<hyper::body::Incoming>> {
        within(RESPONSE_TIMEOUT, "waiting for a response", async {
            sender.send_request(request).await.map_err(io::Error::other)
        })
        .await
    }

    /// Opens one mTLS HTTP/2 connection to a peer, which carries one forwarded call at a time.
    ///
    /// # Errors
    ///
    /// Returns the connect, TLS, or HTTP/2 handshake failure.
    pub async fn connect_h2(&self) -> io::Result<http2::SendRequest<Full<Bytes>>> {
        self.connect_h2_with_windows(PEER_STREAM_WINDOW_BYTES, PEER_CONNECTION_WINDOW_BYTES)
            .await
    }

    pub(in crate::runner) async fn connect_h2_with_windows(
        &self,
        stream_window: u32,
        connection_window: u32,
    ) -> io::Result<http2::SendRequest<Full<Bytes>>> {
        let tls = self.tls().await?;
        let (sender, connection) = http2::Builder::new(TokioExecutor::new())
            .timer(TokioTimer::new())
            .keep_alive_interval(Some(PEER_KEEPALIVE))
            .keep_alive_timeout(PEER_KEEPALIVE)
            .initial_stream_window_size(stream_window)
            .initial_connection_window_size(connection_window)
            .max_frame_size(HTTP2_MAX_FRAME_BYTES)
            .handshake(TokioIo::new(tls))
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            let _ended = connection.await;
        });
        Ok(sender)
    }

    /// Builds a request for `path` on the control plane.
    ///
    /// # Errors
    ///
    /// Returns an invalid-input error when `path` cannot form a request URI.
    pub fn request(
        &self,
        method: http::Method,
        path: &str,
        content_type: Option<&'static str>,
        body: Bytes,
    ) -> io::Result<http::Request<Full<Bytes>>> {
        let mut builder = http::Request::builder()
            .method(method)
            .uri(path)
            .header(http::header::HOST, &self.authority)
            .header(RUNNER_PROTOCOL_HEADER, RUNNER_PROTOCOL_VERSION);
        if let Some(content_type) = content_type {
            builder = builder.header(http::header::CONTENT_TYPE, content_type);
        }
        builder
            .body(Full::new(body))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

/// Runs `work` for at most `limit`; running out is a timed-out error naming what was waited for.
pub(crate) async fn within<T>(
    limit: std::time::Duration,
    what: &str,
    work: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    tokio::time::timeout(limit, work).await.unwrap_or_else(|_| {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "the control plane was silent for {}s while {what}",
                limit.as_secs()
            ),
        ))
    })
}

fn pem_error(error: &rustls_pki_types::pem::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("PEM: {error}"))
}

fn tls_error(error: &rustls::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("TLS: {error}"))
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
