//! The public runner's request handling, independent of the HTTP version that carried it.

mod addressing;
mod checkpoint;
mod command;
mod create;
#[cfg(test)]
mod created_size_tests;
mod detached;
#[cfg(test)]
mod detached_tests;
mod dispatch;
mod download;
#[cfg(test)]
mod download_sizes_tests;
#[cfg(test)]
mod early_tests;
mod egress;
#[cfg(test)]
mod egress_flow_tests;
#[cfg(test)]
mod egress_tests;
mod exchange;
mod exec_contract;
#[cfg(test)]
mod exec_contract_agreement_tests;
#[cfg(test)]
mod exec_params_tests;
#[cfg(test)]
mod exec_refusal_tests;
mod extend;
mod files;
#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod flow_tests;
mod fork;
mod forward;
#[cfg(test)]
mod headers_due_tests;
#[cfg(test)]
mod idle_tests;
mod intake;
mod journal;
mod length;
#[cfg(test)]
mod lifecycle_routes_tests;
mod lifetime;
mod outcome;
#[cfg(test)]
mod outcome_tests;
mod params;
mod pause;
mod plan;
#[cfg(test)]
mod project_scope_tests;
mod ready;
mod recovery;
mod relay;
mod response;
mod restore;
mod routing;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod second_tenant;
mod shell;
#[cfg(test)]
mod size_tests;
mod strays;
#[cfg(test)]
mod strays_tests;
mod stream;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod taken_tests;
#[cfg(test)]
mod tests;
mod timing;
#[cfg(test)]
mod transfer_bounds_tests;
#[cfg(test)]
mod transfer_tests;
mod transitions;
#[cfg(test)]
mod transitions_tests;
mod tunnel;
mod turn;
#[cfg(test)]
mod unread_tests;
#[cfg(test)]
mod unserved_create_tests;
mod upload;
#[cfg(test)]
mod upload_dropped_tests;
#[cfg(test)]
mod upload_link_tests;
mod waiting_read;
#[cfg(test)]
mod zstd_transfer_tests;

use std::{sync::Arc, time::Instant};

use soma::OciImage;

use crate::runner::{
    backend::Backend,
    config::RunnerConfig,
    journal::Journal,
    keys::KeyTable,
    ledger::Ledger,
    peers::Peers,
    public_wire::{self, PlatformError},
    rate_limit::RateLimiter,
    sandboxes::Sandboxes,
    unread::Unread,
    windows::Windows,
};
use crate::tunnel::TunnelTable;

pub use exchange::{RunnerRequest, RunnerResponse};
pub use intake::{BodyRoom, Intake, Unkept};
pub use tunnel::TunnelHandoff;

use checkpoint::CheckpointIndex;
use command::failure_code;
use journal::{entry, refused_sandbox, with_journal};
use timing::{Timing, millis};

/// The largest request body the runner reads: the loopback service's own bound, which a
/// maximal file write needs.
pub const MAX_BODY_BYTES: usize = crate::http::request::MAX_BODY_BYTES;
/// The tenant label a sandbox carries in the state store, so ownership survives a restart.
const TENANT_LABEL_PREFIX: &str = "t-";

/// The public runner: routing, admission, and the facade calls behind each route.
pub struct Runner {
    config: Arc<RunnerConfig>,
    keys: Arc<KeyTable>,
    sandboxes: Arc<Sandboxes>,
    checkpoints: Arc<CheckpointIndex>,
    windows: Arc<Windows>,
    egress_turns: Arc<egress::EgressTurns>,
    egress_closing: Arc<egress::Closing>,
    limiter: RateLimiter,
    backend: Backend,
    journal: Journal,
    admission: Arc<tokio::sync::Semaphore>,
    bodies: Arc<intake::Budget>,
    /// What uploads hold of their bodies on the way to the guest.
    uploads: Arc<intake::Budget>,
    /// The unread answers that hold what a sandbox produced, and every other one: see `length`.
    unread: Arc<Unread>,
    unread_short: Arc<Unread>,
    image: OciImage,
    peers: Option<Peers>,
    tunnels: Arc<TunnelTable>,
}

impl Runner {
    /// # Panics
    ///
    /// Panics if the configured image does not parse; [`RunnerConfig::parse`] has already
    /// refused such a configuration.
    #[must_use]
    pub fn new(config: Arc<RunnerConfig>, backend: Backend, journal: Journal) -> Self {
        let image = OciImage::parse(config.launch.image.clone())
            .expect("the configuration validated the launch image");
        let tunnels = TunnelTable::new(config.tunnel.policy());
        // A runner whose ledger cannot be opened still serves; it only forgets lifetimes when
        // it restarts, and says so here.
        let sandboxes = match Ledger::open(journal.directory()) {
            Ok(ledger) => Sandboxes::persisted(ledger),
            Err(error) => {
                eprintln!("soma-api: runner keeps no sandbox lifetimes across a restart: {error}");
                Sandboxes::new()
            }
        };
        Self {
            admission: Arc::new(tokio::sync::Semaphore::new(config.admission())),
            bodies: intake::Budget::new(),
            uploads: intake::Budget::new(),
            unread: Arc::default(),
            unread_short: Arc::default(),
            keys: Arc::new(KeyTable::new()),
            sandboxes: Arc::new(sandboxes),
            checkpoints: Arc::default(),
            windows: Arc::default(),
            egress_turns: Arc::default(),
            egress_closing: Arc::default(),
            limiter: RateLimiter::new(),
            config,
            backend,
            journal,
            image,
            peers: None,
            tunnels,
        }
    }

    #[must_use]
    pub const fn keys(&self) -> &Arc<KeyTable> {
        &self.keys
    }

    #[must_use]
    pub const fn journal(&self) -> &Journal {
        &self.journal
    }

    #[must_use]
    pub fn sandboxes(&self) -> &Sandboxes {
        &self.sandboxes
    }

    /// Serves one request.
    pub async fn handle(&self, request: RunnerRequest) -> RunnerResponse {
        let mut timing = Timing::default();
        let mut response = self.dispatch(&request, &mut timing).await;
        if let Some(entry) = response.journal.as_mut() {
            entry.ms = millis(request.received.elapsed());
        }
        // A forwarded or streamed answer already carries the timing of the runner that ran it.
        if !response
            .headers
            .iter()
            .any(|(name, _)| *name == "server-timing")
        {
            response.headers.push(("server-timing", timing.header()));
        }
        response
    }

    fn health(&self) -> RunnerResponse {
        let age = millis(self.keys.feed_age(Instant::now()));
        // The prepared pool's depth is not observable through the facade; it is reported as
        // unknown rather than as a number that would mean something else.
        let records = crate::retention::last_sweep()
            .map(|sweep| u64::try_from(sweep.records).unwrap_or(u64::MAX));
        RunnerResponse::new(
            200,
            public_wire::health(self.config.host_tag, age, None, records),
        )
    }
}
