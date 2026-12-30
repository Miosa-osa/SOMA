//! Resident orchestration for portable extra data volumes (`VolumeKind::Data`, slots `0..4`).

mod backing;

use std::path::{Path, PathBuf};

use soma::InstanceId;
use soma_guest::ExtraVolumeStatus;
use soma_hostd::{
    DataVolumeSlotRequest, DataVolumeStageRequest, OperationId, Reply, Request, RequestFingerprint,
};
use soma_vmm::sandbox::ExtraVolumeChange;

use crate::backend::kvm::{KvmBackend, runtime::SOCKET_VARIABLE};
use crate::{ExtraVolumeFailure, ExtraVolumeSuccess, MAX_EXTRA_VOLUMES};

use super::Live;
use backing::{
    call, hostd_socket, nonzero16, nonzero32, open_locked, reply_refusal, slot_request_of,
    status_failure, success_report,
};

impl KvmBackend {
    /// Live-attaches one portable data volume to `(instance, request.slot)`.
    pub(in crate::backend::kvm) fn attach_resident_extra_volume(
        &mut self,
        instance: &InstanceId,
        request: &DataVolumeStageRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        let host_instance = soma_hostd::InstanceId::from_hex(instance.as_str())
            .map_err(|_| ExtraVolumeFailure::InvalidRequest)?;
        if request.instance != host_instance {
            return Err(ExtraVolumeFailure::InvalidRequest);
        }
        if request.slot >= MAX_EXTRA_VOLUMES {
            return Err(ExtraVolumeFailure::InvalidSlot);
        }
        let live = self.addressed(
            instance,
            ExtraVolumeFailure::NotFound,
            ExtraVolumeFailure::Unavailable,
        )?;
        if live.paused {
            return Err(ExtraVolumeFailure::Paused);
        }
        if request.slot >= live.extra_volume_slots {
            return Err(ExtraVolumeFailure::SlotsUnavailable);
        }
        if live.extra_volumes[usize::from(request.slot)].is_some() {
            return Err(ExtraVolumeFailure::AlreadyAttached);
        }
        attach_staged(live, &hostd_socket()?, request)
    }

    /// Live-detaches one portable data volume from `(instance, request.slot)`.
    pub(in crate::backend::kvm) fn detach_resident_extra_volume(
        &mut self,
        instance: &InstanceId,
        request: &DataVolumeSlotRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        let host_instance = soma_hostd::InstanceId::from_hex(instance.as_str())
            .map_err(|_| ExtraVolumeFailure::InvalidRequest)?;
        if request.instance != host_instance {
            return Err(ExtraVolumeFailure::InvalidRequest);
        }
        if request.slot >= MAX_EXTRA_VOLUMES {
            return Err(ExtraVolumeFailure::InvalidSlot);
        }
        let live = self.addressed(
            instance,
            ExtraVolumeFailure::NotFound,
            ExtraVolumeFailure::Unavailable,
        )?;
        if live.paused {
            return Err(ExtraVolumeFailure::Paused);
        }
        if request.slot >= live.extra_volume_slots {
            return Err(ExtraVolumeFailure::SlotsUnavailable);
        }
        detach_live(live, &hostd_socket()?, request)
    }
}

/// Releases every portable data volume attached/staged to `instance` without deleting any volume.
pub(super) fn detach_all_for_instance(instance: &InstanceId) {
    let Some(socket) = std::env::var_os(SOCKET_VARIABLE).map(PathBuf::from) else {
        return;
    };
    let Ok(host_instance) = soma_hostd::InstanceId::from_hex(instance.as_str()) else {
        return;
    };
    let Ok(Reply::DataVolumeList { volumes }) = call(
        &socket,
        &Request::DataVolumeListForInstance {
            instance: host_instance,
        },
    ) else {
        return;
    };
    for entry in volumes {
        let Ok(operation) = OperationId::new(nonzero16()) else {
            continue;
        };
        let Ok(fingerprint) = RequestFingerprint::new(nonzero32()) else {
            continue;
        };
        let detach = DataVolumeSlotRequest {
            operation,
            instance: host_instance,
            volume: entry.volume,
            fingerprint,
            slot: entry.slot,
            tenant: entry.tenant,
        };
        let _ = call(&socket, &Request::DataVolumeDetach(detach));
    }
}

fn attach_staged(
    live: &mut Live,
    socket: &Path,
    request: &DataVolumeStageRequest,
) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
    let staged = call(socket, &Request::DataVolumeStage(request.clone()))?;
    let Reply::DataVolumeStaged {
        volume,
        slot,
        read_only,
        size_bytes,
        path,
        ..
    } = staged
    else {
        return Err(reply_refusal(&staged));
    };
    if volume != request.volume || slot != request.slot || read_only != request.read_only {
        abort_staged(socket, request);
        return Err(ExtraVolumeFailure::Unavailable);
    }
    let file = match open_locked(Path::new(&path), size_bytes, read_only) {
        Ok(file) => file,
        Err(error) => {
            abort_staged(socket, request);
            return Err(error);
        }
    };
    let change = ExtraVolumeChange::Attach {
        slot,
        file,
        read_only,
    };
    match live.held.change_extra_volume(change) {
        Ok(ExtraVolumeStatus::Done) => {}
        Ok(status) => {
            abort_staged(socket, request);
            return Err(status_failure(status));
        }
        Err(_) => {
            abort_staged(socket, request);
            return Err(ExtraVolumeFailure::Unavailable);
        }
    }
    match call(socket, &Request::DataVolumeCommit(slot_request_of(request))) {
        Ok(Reply::DataVolumeAttached {
            volume,
            slot,
            read_only,
            size_bytes,
            ..
        }) => {
            live.extra_volumes[usize::from(slot)] = Some(volume);
            Ok(success_report(
                volume,
                slot,
                read_only,
                Some(size_bytes),
                "attached",
            ))
        }
        Ok(other) => {
            let _ = live
                .held
                .change_extra_volume(ExtraVolumeChange::Detach { slot });
            abort_staged(socket, request);
            Err(reply_refusal(&other))
        }
        Err(error) => {
            let _ = live
                .held
                .change_extra_volume(ExtraVolumeChange::Detach { slot });
            abort_staged(socket, request);
            Err(error)
        }
    }
}

fn detach_live(
    live: &mut Live,
    socket: &Path,
    request: &DataVolumeSlotRequest,
) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
    let slot = request.slot;
    let status = live
        .held
        .change_extra_volume(ExtraVolumeChange::Detach { slot })
        .map_err(|_| ExtraVolumeFailure::Unavailable)?;
    match status {
        ExtraVolumeStatus::Done | ExtraVolumeStatus::NotMounted => {
            live.extra_volumes[usize::from(slot)] = None;
        }
        other => return Err(status_failure(other)),
    }
    match call(socket, &Request::DataVolumeDetach(request.clone()))? {
        Reply::VolumeDetached { volume, .. } => {
            Ok(success_report(volume, slot, false, None, "detached"))
        }
        other => Err(reply_refusal(&other)),
    }
}

fn abort_staged(socket: &Path, request: &DataVolumeStageRequest) {
    let _ = call(socket, &Request::DataVolumeAbort(slot_request_of(request)));
}
