//! The volume store's readiness, as the capacity report states it.

use serde::Serialize;
use soma_hostd::Reply;

use super::VolumeFailure;

/// How long the readiness read waits for the daemon, connect and answer together.
///
/// The capacity report can do without this reading, and its request holds a pooled facade while
/// it waits, so a daemon that listens and does not answer costs a report this much and no more.
#[cfg(target_os = "linux")]
const READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Asks the daemon on `socket` for its store's readiness, within [`READ_LIMIT`].
#[cfg(target_os = "linux")]
pub(super) fn read(socket: &std::path::Path) -> Result<VolumeStoreReport, VolumeFailure> {
    let reply = soma_hostd::client::HostClient::connect_within(socket, READ_LIMIT)
        .and_then(|client| client.call(&soma_hostd::Request::VolumeStoreRead))
        .map_err(|_| VolumeFailure::Transport)?;
    store_report_for(&reply)
}

/// A build with no host daemon socket has no store to read, and says so.
#[cfg(not(target_os = "linux"))]
pub(super) fn read(_socket: &std::path::Path) -> Result<VolumeStoreReport, VolumeFailure> {
    Err(VolumeFailure::Unconfigured)
}

/// What the host's volume store says about accepting a new volume, as `GET /v1/capacity` states it.
///
/// Every value is the daemon's own: the root, the encrypted mount it must be on and the reserve
/// it keeps are the daemon's configuration, and this service restates none of them.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct VolumeStoreReport {
    /// Whether the volume root is on the host's encrypted data mount.
    pub encrypted: bool,
    /// MiB still free on the volume root, or null when the daemon could not measure it.
    pub available_mib: Option<u64>,
    /// MiB the root keeps free for the volumes it already holds.
    pub reserve_mib: u64,
    /// Whether an attach that creates a volume would pass the store's encryption and room checks.
    pub accepts_new_volumes: bool,
}

/// Renders the daemon's readiness reply.
pub(super) fn store_report_for(reply: &Reply) -> Result<VolumeStoreReport, VolumeFailure> {
    const MIB: u64 = 1024 * 1024;
    match reply {
        Reply::VolumeStore {
            encrypted,
            free_bytes,
            reserve_bytes,
        } => {
            let readiness = soma_hostd::StoreReadiness {
                encrypted: *encrypted,
                free_bytes: *free_bytes,
                reserve_bytes: *reserve_bytes,
            };
            Ok(VolumeStoreReport {
                encrypted: *encrypted,
                available_mib: free_bytes.map(|bytes| bytes / MIB),
                // Rounded up, so a reader comparing the two MiB figures never admits a root the
                // daemon would refuse.
                reserve_mib: reserve_bytes.div_ceil(MIB),
                accepts_new_volumes: readiness.accepts_new_volumes(),
            })
        }
        Reply::Failed(code) => Err(VolumeFailure::Refused(*code)),
        _ => Err(VolumeFailure::Transport),
    }
}
