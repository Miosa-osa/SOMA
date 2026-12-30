//! Opening one Instance's volume for the start that is binding a machine to it.
//!
//! It lives apart from the request-shaped surface because it is not a route: the control plane
//! never opens a file, it starts an Instance and the host decides which file that Instance owns.

use std::{path::PathBuf, time::Duration};

use soma_hostd::{
    FailureCode, InstanceId as HostInstance, Reply, Request, VolumeId as HostVolume,
    volume::VolumeState,
};

use super::{FsckReport, VolumeClient, VolumeFailure, exchange, refusal};

/// The volume one Instance owns, as a read rather than a start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedVolume {
    /// The volume.
    pub volume: String,
    /// The state it is in, as the vocabulary names it.
    pub state: &'static str,
}

/// One Instance's volume, opened for the start that is binding a machine to it.
///
/// The path is the host's own, derived by the store from the volume this Instance owns, so a
/// caller never names a file. The repair is this start's receipt: the volume is checked on the
/// host, offline, before any machine holds it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeBinding {
    /// The volume bound to the Instance.
    pub volume: String,
    /// The file the machine binds over its placeholder.
    pub path: PathBuf,
    /// The disk class in GiB.
    pub size_class_gib: u32,
    /// The repair this start ran, in the shape a start reports.
    pub fsck: FsckReport,
}

impl FsckReport {
    /// The receipt one repair outcome code and exit code describe.
    ///
    /// The outcome vocabulary is the host's: 0 is a repair that did not run, 1 a filesystem that
    /// was already consistent, 2 one this run repaired, and anything else a repair that could
    /// not make the volume usable and was therefore refused before any machine held it.
    #[must_use]
    pub fn from_codes(outcome: u8, exit_code: i8) -> Self {
        Self {
            ran: outcome != 0,
            repaired: outcome == 2,
            exit_code: i32::from(exit_code),
            tool: "e2fsck",
            receipt_id: None,
        }
    }
}

impl VolumeClient {
    /// Opens the volume attached to one Instance, repairing it for the start that asked.
    ///
    /// It is the start's half of the volume lifecycle rather than a route: a caller starts an
    /// Instance and the host decides which file that Instance owns.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeFailure::Unconfigured`] when no socket is set, the daemon's own refusal
    /// when the Instance has no attached volume or the volume cannot be made usable, and a
    /// transport failure when the frames cannot be exchanged.
    pub fn binding(&self, instance: &str) -> Result<VolumeBinding, VolumeFailure> {
        let Some(socket) = self.socket.as_deref() else {
            return Err(VolumeFailure::Unconfigured);
        };
        let instance = HostInstance::from_hex(instance).map_err(|_| VolumeFailure::Malformed)?;
        match exchange(socket, &Request::VolumeOpen { instance }, None)? {
            Reply::VolumeOpened {
                volume,
                size_class_gib,
                repair,
                exit_code,
                path,
            } => Ok(VolumeBinding {
                volume: volume.hex(),
                path: PathBuf::from(path),
                size_class_gib,
                fsck: FsckReport::from_codes(repair, exit_code),
            }),
            Reply::Failed(code) => Err(VolumeFailure::Refused(code)),
            _ => Err(VolumeFailure::Malformed),
        }
    }

    /// Reads which volume one Instance owns, without attaching one to find out.
    ///
    /// A stop needs the identity of the volume it is detaching, and a read must not change the
    /// state it is reporting. A caller that can do without the answer sets a `limit` on the wait,
    /// and one that runs out is a transport failure.
    ///
    /// # Errors
    ///
    /// Returns a refusal when ownership cannot be determined. A sandbox without an owned
    /// volume, or a host without a configured volume store, answers `None`.
    pub fn owned(
        &self,
        instance: &str,
        limit: Option<Duration>,
    ) -> Result<Option<OwnedVolume>, VolumeFailure> {
        let Some(socket) = self.socket.as_deref() else {
            return Ok(None);
        };
        let instance = HostInstance::from_hex(instance).map_err(|_| VolumeFailure::Malformed)?;
        match exchange(socket, &Request::VolumeOwned { instance }, limit) {
            Ok(Reply::VolumeOwned { volume, state }) => Ok(Some(OwnedVolume {
                volume: volume.hex(),
                state: refusal::state_name(state),
            })),
            Ok(Reply::Failed(code))
                if FailureCode::from_wire(code) == Some(FailureCode::VolumeMissing) =>
            {
                Ok(None)
            }
            Ok(Reply::Failed(code)) => Err(VolumeFailure::Refused(code)),
            Ok(_) => Err(VolumeFailure::Malformed),
            Err(error) => Err(error),
        }
    }

    /// Whether the daemon is sure that `volume` is not on this host and that it is not making it.
    ///
    /// # Errors
    ///
    /// Returns a failure when it cannot be told: the daemon is copying or deleting the volume, its
    /// root is off its data mount and shows no volume at all, or it did not answer in time.
    pub fn gone(&self, volume: &str, limit: Duration) -> Result<bool, VolumeFailure> {
        let Some(socket) = self.socket.as_deref() else {
            return Err(VolumeFailure::Unconfigured);
        };
        let volume = HostVolume::from_hex(volume).map_err(|_| VolumeFailure::Malformed)?;
        let read = exchange(socket, &Request::VolumeRead { volume }, Some(limit))?;
        says_gone(&read, || Ok(self.store_readiness()?.encrypted))
    }
}

/// Whether `read`, the answer to a read of one volume, says that the volume is gone, where
/// `mounted` says whether the volume root is on its data mount.
pub(super) fn says_gone(
    read: &Reply,
    mounted: impl FnOnce() -> Result<bool, VolumeFailure>,
) -> Result<bool, VolumeFailure> {
    let refused = |code: FailureCode| Err(VolumeFailure::Refused(code as u16));
    match read {
        Reply::VolumeInspected { state, .. } | Reply::DataVolumeInspected { state, .. }
            if *state == VolumeState::Deleting.code() =>
        {
            refused(FailureCode::VolumeBusy)
        }
        Reply::VolumeInspected { .. } | Reply::DataVolumeInspected { .. } => Ok(false),
        Reply::Failed(code)
            if FailureCode::from_wire(*code) == Some(FailureCode::VolumeMissing) =>
        {
            if mounted()? {
                Ok(true)
            } else {
                refused(FailureCode::VolumeEncryption)
            }
        }
        Reply::Failed(code) => Err(VolumeFailure::Refused(*code)),
        _ => Err(VolumeFailure::Malformed),
    }
}
