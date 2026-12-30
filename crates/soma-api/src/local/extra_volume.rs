//! Production facade routing for portable extra data volumes (`VolumeKind::Data`).

use soma::InstanceId;
use soma_hostd::{DataVolumeSlotRequest, DataVolumeStageRequest};
use soma_local::{ExtraVolumeFailure, ExtraVolumeSuccess};

use super::LocalFacade;

impl LocalFacade {
    /// Live-attaches one portable data volume on the running sandbox's machine host.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(super) fn live_attach_data_volume(
        &self,
        instance: &InstanceId,
        request: &DataVolumeStageRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        if !self.volumes.configured() {
            return Err(ExtraVolumeFailure::Unconfigured);
        }
        self.runtime.attach_extra_volume(instance, request)
    }

    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    #[allow(clippy::unused_self)]
    pub(super) const fn live_attach_data_volume(
        &self,
        _instance: &InstanceId,
        _request: &DataVolumeStageRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        Err(ExtraVolumeFailure::Unconfigured)
    }

    /// Detaches one portable data volume: live if the sandbox is running, offline in hostd if
    /// stopped or absent.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(super) fn live_or_offline_detach_data_volume(
        &self,
        instance: &InstanceId,
        request: &DataVolumeSlotRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        if !self.volumes.configured() {
            return Err(ExtraVolumeFailure::Unconfigured);
        }
        match self.runtime.detach_extra_volume(instance, request) {
            Ok(outcome) => Ok(outcome),
            Err(ExtraVolumeFailure::NotFound) => self.volumes.detach_data_volume(request),
            Err(other) => Err(other),
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    #[allow(clippy::unused_self)]
    pub(super) const fn live_or_offline_detach_data_volume(
        &self,
        _instance: &InstanceId,
        _request: &DataVolumeSlotRequest,
    ) -> Result<ExtraVolumeSuccess, ExtraVolumeFailure> {
        Err(ExtraVolumeFailure::Unconfigured)
    }
}
