//! Host daemon client methods and HTTP error mappings for portable extra data volumes.

use soma_hostd::{
    DataVolumeDestroyRequest, DataVolumeEntry, DataVolumeSlotRequest, InstanceId as HostInstance,
    Reply, Request,
};
use soma_local::{
    ExtraVolumeFailure, ExtraVolumeSuccess, data_volume_device, data_volume_mount_point,
};

use crate::capability::MissingCapability;
use crate::envelope::ApiError;

use super::{VolumeClient, VolumeFailure, VolumeReport, exchange, refusal};

impl VolumeClient {
    /// Offline detach of one portable data volume in `soma-hostd` (when the sandbox is stopped/gone).
    ///
    /// # Errors
    ///
    /// Returns [`ExtraVolumeFailure`] on unconfigured socket, daemon refusal, or transport error.
    pub fn detach_data_volume(
        &self,
        request: &DataVolumeSlotRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        let Some(socket) = self.socket.as_deref() else {
            return Err(ExtraVolumeFailure::Unconfigured);
        };
        let reply = exchange(socket, &Request::DataVolumeDetach(request.clone()), None)
            .map_err(volume_to_extra)?;
        match reply {
            Reply::VolumeDetached { volume, .. } => Ok(ExtraVolumeSuccess {
                volume_id: volume.hex(),
                slot: request.slot,
                device: data_volume_device(request.slot).unwrap_or("vdd").to_owned(),
                mount_point: data_volume_mount_point(request.slot).unwrap_or_default(),
                read_only: false,
                size_bytes: None,
                state: "detached".to_owned(),
            }),
            Reply::Failed(code) => Err(ExtraVolumeFailure::HostRefused(code)),
            _ => Err(ExtraVolumeFailure::Unavailable),
        }
    }

    /// Destroys one detached portable data volume in `soma-hostd`.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeFailure`] on unconfigured socket, daemon refusal, or transport error.
    pub fn destroy_data_volume(
        &self,
        request: &DataVolumeDestroyRequest,
    ) -> Result<VolumeReport, VolumeFailure> {
        let Some(socket) = self.socket.as_deref() else {
            return Err(VolumeFailure::Unconfigured);
        };
        let reply = exchange(socket, &Request::DataVolumeDestroy(request.clone()), None)?;
        match reply {
            Reply::VolumeDestroyed { volume, state } => Ok(VolumeReport {
                volume_id: volume.hex(),
                operation: "volume.destroy",
                device: "",
                state: refusal::state_name(state),
                ready: false,
                fsck: None,
                size_class_gib: None,
                kind: Some("data"),
                slot: None,
                mount_point: None,
                read_only: None,
                size_bytes: None,
            }),
            Reply::Failed(code) => Err(VolumeFailure::Refused(code)),
            _ => Err(VolumeFailure::Transport),
        }
    }

    /// Lists all portable data volumes currently attached or staged on `instance`.
    ///
    /// # Errors
    ///
    /// Returns [`VolumeFailure`] when the daemon refuses or transport fails. Returns empty when
    /// no host control socket is configured.
    pub fn data_volumes_for_instance(
        &self,
        instance: &str,
    ) -> Result<Vec<DataVolumeEntry>, VolumeFailure> {
        let Some(socket) = self.socket.as_deref() else {
            return Ok(Vec::new());
        };
        let instance = HostInstance::from_hex(instance).map_err(|_| VolumeFailure::Malformed)?;
        match exchange(
            socket,
            &Request::DataVolumeListForInstance { instance },
            None,
        )? {
            Reply::DataVolumeList { volumes } => Ok(volumes),
            Reply::Failed(code) => Err(VolumeFailure::Refused(code)),
            _ => Err(VolumeFailure::Transport),
        }
    }
}

const fn volume_to_extra(failure: VolumeFailure) -> ExtraVolumeFailure {
    match failure {
        VolumeFailure::Unconfigured => ExtraVolumeFailure::Unconfigured,
        VolumeFailure::Refused(code) => ExtraVolumeFailure::HostRefused(code),
        VolumeFailure::Malformed => ExtraVolumeFailure::InvalidRequest,
        VolumeFailure::RequiresStopped | VolumeFailure::Transport => {
            ExtraVolumeFailure::Unavailable
        }
    }
}

/// Maps a live or offline portable extra data-volume failure to its HTTP refusal.
#[must_use]
pub(crate) fn extra_volume_refusal(failure: ExtraVolumeFailure) -> ApiError {
    match failure {
        ExtraVolumeFailure::Unconfigured => MissingCapability::DurableVolumes.error(),
        ExtraVolumeFailure::NotFound => ApiError::new(
            404,
            "machine_not_found",
            "sandbox instance was not found",
            false,
        ),
        ExtraVolumeFailure::Paused => ApiError::new(
            409,
            "sandbox_paused",
            "the sandbox is paused; resume it before changing extra data volumes",
            false,
        ),
        ExtraVolumeFailure::SlotsUnavailable => ApiError::new(
            409,
            "extra_volume_slots_unavailable",
            "the sandbox Generation does not declare the requested extra volume slot",
            false,
        ),
        ExtraVolumeFailure::InvalidSlot => ApiError::new(
            400,
            "invalid_volume_slot",
            "extra volume slot must be an integer between 0 and 3",
            false,
        ),
        ExtraVolumeFailure::Busy => ApiError::new(
            409,
            "volume_busy",
            "the volume is in use inside the guest; close open files and retry detach",
            false,
        ),
        ExtraVolumeFailure::AlreadyAttached => ApiError::new(
            409,
            "volume_already_attached",
            "the data volume or target slot is already attached",
            false,
        ),
        ExtraVolumeFailure::NotMounted => ApiError::new(
            409,
            "volume_not_mounted",
            "no extra data volume is mounted on that slot",
            false,
        ),
        ExtraVolumeFailure::InvalidFilesystem => ApiError::new(
            409,
            "volume_invalid_filesystem",
            "the backing image does not contain a valid ext4 filesystem",
            false,
        ),
        ExtraVolumeFailure::MountFailed => ApiError::new(
            500,
            "volume_mount_failed",
            "the guest failed to mount or unmount the extra data volume",
            false,
        ),
        ExtraVolumeFailure::InvalidRequest => ApiError::new(
            400,
            "invalid_volume_request",
            "the data volume request is malformed",
            false,
        ),
        ExtraVolumeFailure::HostRefused(code) => refusal::refusal_for(code),
        ExtraVolumeFailure::Unavailable => ApiError::new(
            503,
            "volume_transport",
            "the host control socket or machine host could not be reached",
            true,
        ),
    }
}
