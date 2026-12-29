//! The public SOMA runner: this host answering internet clients directly.
//!
//! The runner is the one-hop path of `ONE-HOP-RUNNER-DESIGN-2026-10-02.md`: TLS and QUIC end
//! here, the API key is checked against a table held in memory, and the sandbox is created,
//! commanded, or destroyed through the same facade the loopback service drives. Nothing on the
//! request path leaves this process. The control plane feeds the key table ahead of time and
//! receives the paperwork afterwards, through the journal and its shipper.
//!
//! It is off unless the service is started with a runner configuration file, and it never
//! replaces the loopback listener: that one stays for local and administrative use.

pub mod backend;
pub mod body;
pub mod clock;
pub mod config;
pub mod control_plane;
#[cfg(target_os = "linux")]
mod descriptors;
pub mod feed;
pub mod feed_client;
pub(crate) mod files;
pub mod idle;
pub mod ids;
pub mod journal;
pub mod journal_reader;
pub mod keys;
pub mod ledger;
pub mod limits;
pub mod owner;
pub mod peers;
pub mod principal;
mod public_bind;
pub mod public_wire;
pub mod quic;
mod quic_answer;
mod quic_connection;
mod quic_frames;
mod quic_idle;
mod quic_request;
mod quic_stream;
pub mod rate_limit;
pub mod refusals;
pub mod sandboxes;
pub mod scopes;
pub mod service;
pub mod shipper;
pub mod starting;
pub mod tls;
pub mod transport;
pub mod unread;
pub mod windows;

use std::{io, net::SocketAddr, sync::Arc, thread, time::Duration};

pub use backend::{Backend, FacadeOpener};
pub use config::RunnerConfig;
pub use journal::Journal;
pub use keys::KeyTable;
pub use service::Runner;

/// A started runner.
pub struct RunnerHandle {
    /// The bound public address; TCP and UDP share it.
    pub address: SocketAddr,
    pub thread: thread::JoinHandle<()>,
}

/// How often the runner looks for expired sandboxes and stale destroyed records, and for egress
/// windows that have run out.
const REAP_INTERVAL: Duration = Duration::from_secs(1);
/// How often the runner drops the indexed checkpoints its host no longer holds.
const CHECKPOINT_PRUNE_INTERVAL: Duration = Duration::from_mins(5);

/// Starts the runner on its own asynchronous runtime, on its own thread.
///
/// `admission` is the one the service's loopback listener counts against. Both surfaces lease
/// from one pool and the bounds are on that pool, so the runner's turn-taking calls, its
/// destroys and its waiting terminal reads are counted against the same bounds. There is no way
/// to start a runner without saying which bounds it shares.
///
/// Everything that can fail on bad configuration fails here, before this returns: the
/// certificate is read, the journal is opened, and both public sockets are bound. A runner that
/// starts is therefore a runner that can serve, and a misconfiguration stops the service at
/// startup rather than leaving it half listening.
///
/// # Errors
///
/// Returns the first setup failure: an unreadable certificate or key, a journal that cannot be
/// opened, or a public address that cannot be bound.
pub fn spawn(
    config: RunnerConfig,
    opener: FacadeOpener,
    admission: &crate::CreateAdmission,
) -> io::Result<RunnerHandle> {
    #[cfg(target_os = "linux")]
    descriptors::raise_limit(&config);
    let backend = Backend::new(opener).sharing(admission);
    let worker_threads = thread::available_parallelism().map_or(4, |count| count.get().min(16));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .thread_name("soma-runner")
        .enable_all()
        .build()?;
    let config = Arc::new(config);
    let started = runtime.block_on(start(Arc::clone(&config), backend))?;
    let address = started.address;
    let thread = thread::Builder::new()
        .name("soma-runner".to_owned())
        .spawn(move || {
            runtime.block_on(started.serve());
        })?;
    Ok(RunnerHandle { address, thread })
}

/// The bound, ready-to-serve runner and everything it runs beside its listeners.
struct Started {
    runner: Arc<Runner>,
    /// The private listener other runners forward to, when peers are configured.
    private: Option<(tokio::net::TcpListener, tokio_rustls::TlsAcceptor)>,
    address: SocketAddr,
    tcp: tokio::net::TcpListener,
    quic: quinn::Endpoint,
    tls: Arc<tls::CertificateStore>,
    /// The certificates of the private links, watched as the public one is.
    links: Vec<(&'static str, Arc<tls::CertificateStore>)>,
    config: Arc<RunnerConfig>,
}

async fn start(config: Arc<RunnerConfig>, backend: Backend) -> io::Result<Started> {
    let load = |certificate: &std::path::Path, key: &std::path::Path| {
        tls::CertificateStore::load(certificate.to_owned(), key.to_owned()).map(Arc::new)
    };
    let certificates = load(&config.tls.certificate, &config.tls.private_key)?;
    let link = &config.control_plane;
    let shown = load(&link.certificate, &link.private_key)?;
    let control_plane = Arc::new(control_plane::Client::new(link, &shown)?);
    let mut links = vec![("control-plane", shown)];
    let journal = Journal::open(&config.journal.directory, &config.runner)?;
    let mut runner = Runner::new(Arc::clone(&config), backend, journal);
    let private = match &config.peers {
        Some(peers) => {
            let shown = load(&peers.certificate, &peers.private_key)?;
            runner.set_peers(peers::Peers::new(peers, &shown)?);
            let bound = peers::bind_private(peers, &shown).await?;
            links.push(("peer", shown));
            Some(bound)
        }
        None => None,
    };
    let runner = Arc::new(runner);
    runner.recover_before_serving().await;
    let (tcp, address, quic) = public_bind::bind_pair(config.listen, |address| {
        quic::bind_quic(address, &certificates)
    })
    .await?;
    feed_client::spawn(Arc::clone(&control_plane), Arc::clone(runner.keys()));
    shipper::spawn(
        control_plane,
        runner.journal().clone(),
        config.journal.batch_lines,
    );
    eprintln!("soma-api: runner {} listening on {address}", config.runner);
    Ok(Started {
        runner,
        private,
        address,
        tcp,
        quic,
        tls: certificates,
        links,
        config,
    })
}

impl Started {
    async fn serve(self) {
        let reaper = Arc::clone(&self.runner);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(REAP_INTERVAL);
            loop {
                interval.tick().await;
                reaper.reap().await;
            }
        });
        // Apart from the reaper: a pass of it can wait on a destroy, and a window that has run
        // out is closed on time all the same.
        let sweeper = Arc::clone(&self.runner);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(REAP_INTERVAL);
            loop {
                interval.tick().await;
                sweeper.sweep_windows();
            }
        });
        // Apart from the reaper as well: a machine that does not go delays no sandbox's end.
        let strays = Arc::clone(&self.runner);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(REAP_INTERVAL);
            loop {
                interval.tick().await;
                strays.end_strays().await;
            }
        });
        let pruner = Arc::clone(&self.runner);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(CHECKPOINT_PRUNE_INTERVAL);
            loop {
                interval.tick().await;
                pruner.prune_checkpoints().await;
            }
        });
        tokio::spawn(tls::watch(Arc::clone(&self.tls), "public"));
        for (which, certificate) in self.links {
            tokio::spawn(tls::watch(certificate, which));
        }
        if let Some((listener, acceptor)) = self.private {
            tokio::spawn(peers::serve_private(
                listener,
                acceptor,
                Arc::clone(&self.runner),
            ));
        }
        let per_ip = limits::PerIp::new(self.config.max_connections_per_ip);
        // One cap for both listeners: a connection counts the same whichever it arrived on.
        let connections = Arc::new(tokio::sync::Semaphore::new(self.config.max_connections));
        let tcp = transport::serve_tcp(
            self.tcp,
            Arc::clone(&self.tls),
            Arc::clone(&self.runner),
            Arc::clone(&connections),
            Arc::clone(&per_ip),
        );
        let quic = quic::serve_quic(self.quic, Arc::clone(&self.runner), connections, per_ip);
        tokio::join!(tcp, quic);
    }
}
