//! The volume store's readiness, as the capacity report states it.

use serde::Serialize;
use soma_hostd::Reply;

use super::VolumeFailure;

/// Asks the daemon on `socket` for its store's readiness, within [`super::READ_LIMIT`].
pub(super) fn read(socket: &std::path::Path) -> Result<VolumeStoreReport, VolumeFailure> {
    let request = soma_hostd::Request::VolumeStoreRead;
    store_report_for(&super::exchange(socket, &request, Some(super::READ_LIMIT))?)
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
