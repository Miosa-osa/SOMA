//! The durable data volume surface of ADR 0053 Step A, as a client of the host daemon.
//!
//! This module owns no volume state. The store lives inside `soma-hostd`, and this is the client
//! that encodes the daemon's own frames, exchanges them over the host control socket, and answers
//! with the outcome the daemon sent or its stable refusal.
//! When no socket is configured every operation reports the missing capability rather than an
//! invented answer, which is the rule the rest of this service already follows.

use std::{path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use soma_hostd::client::HostClient;
use soma_hostd::{
    AttachFrame, DetachFrame, GenerationId, InstanceId as HostInstance,
    OperationId as HostOperation, Reply, Request, RequestFingerprint, VolumeId as HostVolume,
};

pub use binding::{OwnedVolume, VolumeBinding};
pub(crate) use data::extra_volume_refusal;
pub use report::VolumeReport;
pub(crate) use report::report_for;
pub use store::VolumeStoreReport;
#[cfg(test)]
use store::store_report_for;

mod binding;
mod data;
mod refusal;
mod report;
mod store;
#[cfg(test)]
mod tests;

/// The environment variable naming the host control socket. Unset means no volume is served.
pub const HOSTD_SOCKET_ENV: &str = "SOMA_HOSTD_SOCKET";
/// The device a Step A volume is bound to.
pub const VOLUME_DEVICE: &str = "vdc";

/// How long a read this service can do without waits for the daemon, connect and answer together.
///
/// Its caller holds a pooled facade meanwhile, so a daemon that listens and does not answer costs
/// this much and no more.
pub(crate) const READ_LIMIT: Duration = Duration::from_secs(1);

/// One volume operation, named on the path like every other operation in this service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeOperation {
    Attach,
    Detach,
    Destroy,
    Read,
}

impl VolumeOperation {
    /// The operation name the response envelope reports.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Attach => "volume.attach",
            Self::Detach => "volume.detach",
            Self::Destroy => "volume.destroy",
            Self::Read => "volume.read",
        }
    }

    /// Whether the operation carries a request body.
    #[must_use]
    pub const fn has_body(self) -> bool {
        !matches!(self, Self::Read)
    }
}

/// The request body of one volume operation, as the control plane sends it.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct VolumeBody {
    #[serde(default)]
    pub operation_id: String,
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub volume_id: String,
    #[serde(default)]
    pub request_fingerprint: String,
    #[serde(default)]
    pub size_class_gib: u32,
    #[serde(default)]
    pub generation_id: Option<String>,
    #[serde(default)]
    pub tenant: Option<String>,
    /// `"workspace"` (default) or `"data"` (portable extra data volume, slots `0..=3`).
    #[serde(default)]
    pub kind: Option<String>,
    /// Target extra data-volume slot (`0..=3`), required when `kind == "data"` on attach/detach.
    #[serde(default)]
    pub slot: Option<u8>,
    /// Mount both the host block device and guest ext4 filesystem read-only (`kind == "data"`).
    #[serde(default)]
    pub read_only: bool,
    /// Exact provisioned size in bytes for `kind == "data"` (`0` preserves existing volume size).
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

/// The repair receipt one attach or one start carries.
///
/// The host keeps no record of a repair, so there is no identifier to name one by: `receipt_id`
/// is null rather than invented, and a lost answer loses what it said.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FsckReport {
    pub ran: bool,
    pub repaired: bool,
    pub exit_code: i32,
    pub tool: &'static str,
    pub receipt_id: Option<String>,
}

/// Why a volume operation could not be answered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VolumeFailure {
    /// No host control socket is configured, so no volume can be served.
    Unconfigured,
    /// The daemon refused with a stable code.
    Refused(u16),
    /// The request named something the wire cannot carry.
    Malformed,
    /// The current volume operation requires a stopped sandbox.
    RequiresStopped,
    /// The frames could not be exchanged.
    Transport,
}

/// The socket path one environment value selects; absent or blank means unconfigured.
#[must_use]
pub fn socket_from(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// A client of the host daemon's volume operations.
pub struct VolumeClient {
    socket: Option<PathBuf>,
}

impl VolumeClient {
    /// Reads the control socket from the environment; unset or blank means unconfigured.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            socket: socket_from(std::env::var_os(HOSTD_SOCKET_ENV)),
        }
    }

    /// A client for one exact socket path, or one that serves nothing when it is absent.
    #[must_use]
    pub fn at(socket: Option<PathBuf>) -> Self {
        Self { socket }
    }

    /// Whether a host control socket is configured.
    #[must_use]
    pub const fn configured(&self) -> bool {
        self.socket.is_some()
    }

    /// Performs one volume operation against the host daemon.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeFailure::Unconfigured`] when no socket is set, [`VolumeFailure::Malformed`]
    /// when the request cannot be carried, the daemon's own refusal, or a transport failure.
    pub fn call(
        &self,
        operation: VolumeOperation,
        body: &VolumeBody,
    ) -> Result<VolumeReport, VolumeFailure> {
        let Some(socket) = self.socket.as_deref() else {
            return Err(VolumeFailure::Unconfigured);
        };
        let request = request_for(operation, body)?;
        let reply = exchange(socket, &request, None)?;
        report_for(operation, body, &reply)
    }

    /// Reads whether the host's volume store would accept a new volume.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeFailure::Unconfigured`] when no socket is set, the daemon's refusal, which
    /// is what a daemon built before this read answers, or a transport failure, which is also
    /// what a daemon that does not answer within the read's bound becomes.
    pub fn store_readiness(&self) -> Result<VolumeStoreReport, VolumeFailure> {
        let Some(socket) = self.socket.as_deref() else {
            return Err(VolumeFailure::Unconfigured);
        };
        store::read(socket)
    }
}

/// Builds the daemon frame one request carries.
pub(crate) fn request_for(
    operation: VolumeOperation,
    body: &VolumeBody,
) -> Result<Request, VolumeFailure> {
    let volume = HostVolume::from_hex(&body.volume_id).map_err(|_| VolumeFailure::Malformed)?;
    if operation == VolumeOperation::Read {
        return Ok(Request::VolumeRead { volume });
    }
    let operation_id =
        HostOperation::from_hex(&body.operation_id).map_err(|_| VolumeFailure::Malformed)?;
    let fingerprint = RequestFingerprint::from_hex(&body.request_fingerprint)
        .map_err(|_| VolumeFailure::Malformed)?;
    let instance =
        HostInstance::from_hex(&body.instance_id).map_err(|_| VolumeFailure::Malformed)?;
    let frame = DetachFrame {
        operation: operation_id,
        instance,
        volume,
        fingerprint,
    };
    match operation {
        VolumeOperation::Detach => Ok(Request::VolumeDetach(frame)),
        VolumeOperation::Destroy => Ok(Request::VolumeDestroy(frame)),
        _ => {
            let generation = body
                .generation_id
                .as_deref()
                .ok_or(VolumeFailure::Malformed)?;
            let generation =
                GenerationId::from_hex(generation).map_err(|_| VolumeFailure::Malformed)?;
            let tenant = body.tenant.clone().ok_or(VolumeFailure::Malformed)?;
            Ok(Request::VolumeAttach(AttachFrame {
                operation: operation_id,
                instance,
                volume,
                fingerprint,
                size_class_gib: body.size_class_gib,
                generation,
                tenant,
            }))
        }
    }
}

/// Exchanges one frame with the host daemon, within `limit` when the caller sets one.
#[cfg(target_os = "linux")]
fn exchange(
    socket: &std::path::Path,
    request: &Request,
    limit: Option<Duration>,
) -> Result<Reply, VolumeFailure> {
    limit
        .map_or_else(
            || HostClient::connect(socket),
            |limit| HostClient::connect_within(socket, limit),
        )
        .and_then(|client| client.call(request))
        .map_err(|_| VolumeFailure::Transport)
}

/// A build with no host daemon socket cannot serve a volume, and says so.
#[cfg(not(target_os = "linux"))]
fn exchange(
    _socket: &std::path::Path,
    _request: &Request,
    _limit: Option<Duration>,
) -> Result<Reply, VolumeFailure> {
    Err(VolumeFailure::Unconfigured)
}
