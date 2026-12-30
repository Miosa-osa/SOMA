//! Daemon dispatch for portable extra data volumes (`VolumeKind::Data`).

use crate::volume::{DataVolumeDestroyRequest, DataVolumeSlotRequest, DataVolumeStageRequest};
use crate::{
    DataVolumeEntry, InstanceId, Reply, VolumeId, VolumeKind, VolumeState, VolumeStore,
    failure_code, volume_failure_code,
};

pub(super) fn read_volume<V: VolumeStore>(volumes: &V, volume: VolumeId) -> Reply {
    match volumes.inspect(volume) {
        Ok(read) if read.kind == VolumeKind::Data => Reply::DataVolumeInspected {
            volume: read.volume,
            state: read.state.code(),
            slot: read.slot,
            read_only: read.read_only,
            size_bytes: read.size_bytes,
        },
        Ok(read) => Reply::VolumeInspected {
            volume: read.volume,
            state: read.state.code(),
            size_class_gib: read.size_class_gib,
        },
        Err(error) => Reply::Failed(failure_code(volume_failure_code(&error))),
    }
}

pub(super) fn stage<V: VolumeStore>(volumes: &V, request: &DataVolumeStageRequest) -> Reply {
    match volumes.stage_data_volume(request) {
        Ok(binding) => Reply::DataVolumeStaged {
            volume: binding.volume,
            slot: binding.slot,
            read_only: binding.read_only,
            size_bytes: binding.size_bytes,
            repair: binding.repair.outcome.code(),
            exit_code: binding.repair.exit_code,
            path: binding.path.to_string_lossy().into_owned(),
        },
        Err(error) => Reply::Failed(failure_code(volume_failure_code(&error))),
    }
}

pub(super) fn commit<V: VolumeStore>(volumes: &V, request: &DataVolumeSlotRequest) -> Reply {
    match volumes.commit_data_volume(request) {
        Ok(attached) => Reply::DataVolumeAttached {
            volume: attached.volume,
            slot: attached.slot,
            read_only: attached.read_only,
            size_bytes: attached.size_bytes,
            state: attached.state.code(),
        },
        Err(error) => Reply::Failed(failure_code(volume_failure_code(&error))),
    }
}

pub(super) fn abort<V: VolumeStore>(volumes: &V, request: &DataVolumeSlotRequest) -> Reply {
    match volumes.abort_data_volume(request) {
        Ok(outcome) => Reply::VolumeDetached {
            volume: outcome.volume,
            state: outcome.state.code(),
        },
        Err(error) => Reply::Failed(failure_code(volume_failure_code(&error))),
    }
}

pub(super) fn detach<V: VolumeStore>(volumes: &V, request: &DataVolumeSlotRequest) -> Reply {
    match volumes.detach_data_volume(request) {
        Ok(outcome) => Reply::VolumeDetached {
            volume: outcome.volume,
            state: outcome.state.code(),
        },
        Err(error) => Reply::Failed(failure_code(volume_failure_code(&error))),
    }
}

pub(super) fn destroy<V: VolumeStore>(volumes: &V, request: &DataVolumeDestroyRequest) -> Reply {
    match volumes.destroy_data_volume(request) {
        Ok(()) => Reply::VolumeDestroyed {
            volume: request.volume,
            state: VolumeState::Deleting.code(),
        },
        Err(error) => Reply::Failed(failure_code(volume_failure_code(&error))),
    }
}

pub(super) fn list_for_instance<V: VolumeStore>(volumes: &V, instance: InstanceId) -> Reply {
    match volumes.list_data_volumes_for_instance(instance) {
        Ok(list) => Reply::DataVolumeList {
            volumes: list
                .into_iter()
                .map(|item| DataVolumeEntry {
                    volume: item.volume,
                    slot: item.slot,
                    read_only: item.read_only,
                    size_bytes: item.size_bytes,
                    state: item.state.code(),
                    tenant: item.tenant,
                })
                .collect(),
        },
        Err(error) => Reply::Failed(failure_code(volume_failure_code(&error))),
    }
}
