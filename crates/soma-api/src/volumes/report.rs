//! What one volume operation answers, rendered from the daemon's reply.

use serde::Serialize;
use soma_hostd::Reply;
use soma_local::{ExtraVolumeSuccess, data_volume_device, data_volume_mount_point};

use super::{
    FsckReport, VOLUME_DEVICE, VolumeBody, VolumeFailure, VolumeOperation, refusal::state_name,
};

/// What one volume operation answered.
#[derive(Clone, Debug, Serialize)]
pub struct VolumeReport {
    pub volume_id: String,
    pub operation: &'static str,
    pub device: &'static str,
    pub state: &'static str,
    pub ready: bool,
    pub fsck: Option<FsckReport>,
    /// The disk class the volume has, which an attach that names a larger one does not change.
    /// Absent where the host did not say it, and to a request from before it was told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_class_gib: Option<u32>,
    /// Volume kind (`"data"` for portable extra data volumes; omitted for workspace volumes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<&'static str>,
    /// Attached extra-volume slot (`0..=3`), present for portable data volumes when attached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<u8>,
    /// Fixed host-controlled mount point (`/mnt/volumes/<slot>`), present for portable data volumes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mount_point: Option<String>,
    /// Whether the portable data volume is mounted read-only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    /// Exact provisioned size in bytes for portable data volumes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

impl VolumeReport {
    /// Builds a [`VolumeReport`] from one confirmed portable extra data-volume transition.
    #[must_use]
    pub fn from_data(operation: &'static str, success: ExtraVolumeSuccess) -> Self {
        let ready = success.state == "attached";
        let state = if ready { "attached" } else { "detached" };
        Self {
            volume_id: success.volume_id,
            operation,
            device: data_volume_device(success.slot).unwrap_or("vdd"),
            state,
            ready,
            fsck: None,
            size_class_gib: None,
            kind: Some("data"),
            slot: Some(success.slot),
            mount_point: Some(success.mount_point),
            read_only: Some(success.read_only),
            size_bytes: success.size_bytes,
        }
    }
}

/// Renders one daemon reply as the report the control plane reads.
pub(crate) fn report_for(
    operation: VolumeOperation,
    body: &VolumeBody,
    reply: &Reply,
) -> Result<VolumeReport, VolumeFailure> {
    let report = |state: u8, fsck, size_class_gib| {
        Ok(VolumeReport {
            volume_id: body.volume_id.clone(),
            operation: operation.name(),
            device: VOLUME_DEVICE,
            state: state_name(state),
            ready: state == 1,
            fsck,
            size_class_gib,
            kind: None,
            slot: None,
            mount_point: None,
            read_only: None,
            size_bytes: None,
        })
    };
    match reply {
        Reply::VolumeAttached {
            state,
            repair,
            exit_code,
            ..
        } => {
            let fsck = (*repair != 0).then(|| FsckReport::from_codes(*repair, *exit_code));
            report(*state, fsck, None)
        }
        Reply::VolumeInspected {
            state,
            size_class_gib,
            ..
        } => report(*state, None, Some(*size_class_gib)),
        Reply::DataVolumeInspected {
            volume,
            state,
            slot,
            read_only,
            size_bytes,
        } => Ok(VolumeReport {
            volume_id: volume.hex(),
            operation: operation.name(),
            device: slot.and_then(data_volume_device).unwrap_or(""),
            state: state_name(*state),
            ready: *state == 1,
            fsck: None,
            size_class_gib: None,
            kind: Some("data"),
            slot: *slot,
            mount_point: slot.and_then(data_volume_mount_point),
            read_only: Some(*read_only),
            size_bytes: Some(*size_bytes),
        }),
        Reply::VolumeDetached { state, .. } | Reply::VolumeDestroyed { state, .. } => {
            report(*state, None, None)
        }
        Reply::Failed(code) => Err(VolumeFailure::Refused(*code)),
        _ => Err(VolumeFailure::Transport),
    }
}
