use std::path::Path;

use soma_hostd::{
    AttachRequest, FailureCode, Reply, Request, VolumeId, client::HostClient,
    volume::WorkspaceImportRequest,
};

use crate::{CheckpointFailure, CheckpointReceipt, ColdWorkspaceTarget, ImportRefusal};

pub(crate) fn import_cold_workspace(
    stage: &Path,
    expected: &CheckpointReceipt,
    target: &ColdWorkspaceTarget,
) -> Result<(), ImportRefusal> {
    let rejected = |_| CheckpointFailure::CaptureRefused;
    let archive = expected
        .volume
        .as_ref()
        .ok_or(CheckpointFailure::NotFound)?;
    if archive.bytes % (1 << 30) != 0 {
        return Err(CheckpointFailure::CaptureRefused.into());
    }
    let size_class_gib = u32::try_from(archive.bytes >> 30).map_err(rejected)?;
    let digest =
        soma::GenerationId::new(&archive.digest).map_err(|_| CheckpointFailure::CaptureRefused)?;
    let bytes = super::generation_bytes(&digest).map_err(|_| CheckpointFailure::CaptureRefused)?;
    let target_volume =
        VolumeId::from_hex(&target.volume).map_err(|_| CheckpointFailure::CaptureRefused)?;
    let target_generation = super::generation_bytes(&target.generation)
        .map_err(|_| CheckpointFailure::CaptureRefused)?;
    let request = Request::WorkspaceImport(WorkspaceImportRequest {
        source: soma_hostd::InstanceId::from_hex(expected.instance_id.as_str())
            .map_err(|_| CheckpointFailure::CaptureRefused)?,
        checkpoint: soma_hostd::OperationId::from_hex(expected.checkpoint_id.as_str())
            .map_err(|_| CheckpointFailure::CaptureRefused)?,
        digest: soma_hostd::RequestFingerprint::new(bytes)
            .map_err(|_| CheckpointFailure::CaptureRefused)?,
        destination: AttachRequest {
            instance: soma_hostd::InstanceId::from_hex(target.instance.as_str())
                .map_err(|_| CheckpointFailure::CaptureRefused)?,
            operation: soma_hostd::OperationId::from_hex(target.operation.as_str())
                .map_err(|_| CheckpointFailure::CaptureRefused)?,
            generation: soma_hostd::GenerationId::new(target_generation)
                .map_err(|_| CheckpointFailure::CaptureRefused)?,
            tenant: target.tenant.clone(),
            volume: target_volume,
            size_class_gib,
            fingerprint: soma_hostd::RequestFingerprint::new(bytes)
                .map_err(|_| CheckpointFailure::CaptureRefused)?,
        },
    });
    let socket = std::env::var_os(super::super::runtime::SOCKET_VARIABLE)
        .ok_or(CheckpointFailure::Unsupported)?;
    super::verify_import(stage, expected)?.install()?;
    let reply = HostClient::connect(Path::new(&socket))
        .and_then(|client| client.call(&request))
        .map_err(|_| CheckpointFailure::Unconfirmed)?;
    match reply {
        Reply::VolumeOpened {
            volume,
            size_class_gib: class,
            ..
        } if volume == target_volume && class == size_class_gib => Ok(()),
        refused => Err(refusal(&refused)),
    }
}

/// What an answer of the store that installed no workspace says about the import.
///
/// Only a disk that is not the one the receipt names, and an operation or a destination already
/// used for another import, are the request's fault. Every other code is a fault of the host.
fn refusal(reply: &Reply) -> ImportRefusal {
    let Reply::Failed(code) = reply else {
        return CheckpointFailure::Unconfirmed.into();
    };
    match FailureCode::from_wire(*code) {
        Some(FailureCode::Capacity) => ImportRefusal::NoSpace,
        Some(FailureCode::VolumeBusy) => ImportRefusal::Busy,
        Some(FailureCode::Conflict | FailureCode::VolumeGeometry) => {
            CheckpointFailure::CaptureRefused.into()
        }
        _ => CheckpointFailure::Storage.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All were answered as a receipt that does not match the capture.
    #[test]
    fn a_full_busy_or_failing_store_is_told_from_a_refused_receipt() {
        let refused = |code: FailureCode| refusal(&Reply::Failed(code as u16));
        assert_eq!(refused(FailureCode::Capacity), ImportRefusal::NoSpace);
        assert_eq!(refused(FailureCode::VolumeBusy), ImportRefusal::Busy);
        for (code, failure) in [
            (FailureCode::Ledger, CheckpointFailure::Storage),
            (FailureCode::VolumeEncryption, CheckpointFailure::Storage),
            (FailureCode::Conflict, CheckpointFailure::CaptureRefused),
            (
                FailureCode::VolumeGeometry,
                CheckpointFailure::CaptureRefused,
            ),
        ] {
            assert_eq!(refused(code), ImportRefusal::Checkpoint(failure));
        }
    }
}
