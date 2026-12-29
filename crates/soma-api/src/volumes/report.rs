//! What one volume operation answers, rendered from the daemon's reply.

use serde::Serialize;
use soma_hostd::Reply;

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
        Reply::VolumeDetached { state, .. } | Reply::VolumeDestroyed { state, .. } => {
            report(*state, None, None)
        }
        Reply::Failed(code) => Err(VolumeFailure::Refused(*code)),
        _ => Err(VolumeFailure::Transport),
    }
}
