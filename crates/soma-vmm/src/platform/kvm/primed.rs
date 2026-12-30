//! Two-stage sterile preparation and tenant claim for jailed prewarmed workers.
//!
//! Stage 1 (`prepare_sterile_generation`) restores the immutable Generation inside the jail and
//! parks its paused vCPUs with zero tenant identity, zero writable overlay, zero volume, and zero
//! network endpoint.
//! Stage 2 (`attach_claimed`) binds the claiming Instance's freshly transferred descriptors before
//! `authenticate_repair_and_ready` assigns authority and unpauses the vCPUs.

use soma_kvm::{
    DeviceSet, MachineContract,
    memory_layout::{GuestLayout, HotplugRegion},
    x86_64::{Hypervisor, SnapshotObjects},
};

use crate::{
    Generation, Launch, Recovery,
    platform::{ClaimResources, RestoreFailure, RestoreProgress, RestoreStep, RestoredMachine},
    sandbox::{Session, SessionError, SterileSpec},
};

use super::{KvmPlatform, MachineResources, faults};

impl KvmPlatform {
    /// Restores one identity-free Generation from sealed read-only descriptors and parks the VM.
    pub(super) fn prepare_sterile_generation(
        &mut self,
        generation: &Generation,
    ) -> Result<(), RestoreFailure> {
        let Some(resources) = self.resources.take() else {
            return Err(RestoreFailure::at_restore(Recovery::DoNotRetry));
        };
        // Security invariant: a prewarmed jail must hold zero tenant-writable disks and zero
        // network endpoints before a tenant claims it.
        if self.recovery.is_some()
            || resources.overlay.is_some()
            || resources.volume.is_some()
            || resources.network.is_some()
        {
            return Err(RestoreFailure::at_restore(Recovery::DoNotRetry));
        }
        let declared = generation.devices();
        let machine = generation.machine();
        let volume_capacity_bytes = declared.volume_capacity().map(std::num::NonZeroU64::get);
        if declared.extra_volumes() > 0 && volume_capacity_bytes.is_none() {
            return Err(RestoreFailure::at_restore(Recovery::DoNotRetry));
        }
        let overlay_capacity_bytes = declared
            .writable_disk()
            .then_some(machine.writable_disk().get());
        let Some(contract) = MachineContract::require(machine.contract().get()).ok() else {
            return Err(RestoreFailure::at_restore(faults::restore_recovery(
                SessionError::Create,
            )));
        };
        let hotplug = match machine.hotplug() {
            None => None,
            Some(bytes) => {
                let Some(region) = GuestLayout::new(machine.memory().get())
                    .ok()
                    .and_then(|layout| HotplugRegion::new(layout, bytes.get()).ok())
                else {
                    return Err(RestoreFailure::at_restore(faults::restore_recovery(
                        SessionError::Create,
                    )));
                };
                Some(region)
            }
        };
        let MachineResources {
            kvm,
            state,
            memory,
            root,
            ..
        } = resources;
        let spec = SterileSpec {
            objects: SnapshotObjects::adopt(state, memory, None),
            hypervisor: Hypervisor::Adopted(kvm),
            root,
            overlay_capacity_bytes,
            memory_bytes: machine.memory().get(),
            vcpus: machine.vcpus().get(),
            contract,
            devices: DeviceSet::new(declared.writable_disk(), declared.network())
                .with_mem(hotplug.is_some())
                .with_volume(volume_capacity_bytes.is_some())
                .with_extra_volumes(declared.extra_volumes()),
            hotplug,
            volume_capacity_bytes,
            // Prewarmed memory is privately mapped without transparent hugepages.
            huge_pages: false,
        };
        match Session::prepare(spec) {
            Ok(session) => {
                self.session = Some(session);
                self.prepared_generation = Some(generation.clone());
                self.checkpoint_geometry = Some((
                    *generation.id().as_bytes(),
                    contract,
                    declared.writable_disk(),
                    volume_capacity_bytes.is_some(),
                ));
                Ok(())
            }
            Err(error) => Err(RestoreFailure::at_restore(faults::restore_recovery(error))),
        }
    }

    /// Validates and binds per-Instance descriptors transferred via `SCM_RIGHTS` onto the parked
    /// sterile VM before `authenticate_repair_and_ready` assigns authority and unpauses it.
    pub(super) fn attach_claimed(
        &mut self,
        launch: &Launch,
        claim: ClaimResources,
    ) -> Result<RestoredMachine, RestoreFailure> {
        let Some(prepared) = self.prepared_generation.take() else {
            return Err(RestoreFailure::at_restore(Recovery::DoNotRetry));
        };
        if self.session.is_none() || launch.huge_pages() || launch.generation() != &prepared {
            return Err(RestoreFailure::at_restore(Recovery::DoNotRetry));
        }
        let declared = prepared.devices();
        if claim.network.is_some() && !declared.network() {
            return Err(RestoreFailure::at_restore(Recovery::DoNotRetry));
        }
        let overlay_ok = match (&claim.overlay, declared.writable_disk()) {
            (None, false) => true,
            (Some(file), true) => file.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.len() == prepared.machine().writable_disk().get()
            }),
            _ => false,
        };
        if !overlay_ok {
            return Err(RestoreFailure::at_restore(Recovery::DoNotRetry));
        }
        let volume_ok = match (&claim.volume, declared.volume_capacity()) {
            (None, None) => true,
            (Some(file), Some(capacity)) => file
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == capacity.get()),
            _ => false,
        };
        if !volume_ok {
            return Err(RestoreFailure::at_restore(Recovery::DoNotRetry));
        }
        self.overlay = claim.overlay;
        self.volume = claim.volume;
        self.network = claim.network;
        RestoredMachine::from_observation(RestoreProgress::from_steps([
            RestoreStep::ArtifactsVerified,
            RestoreStep::MachineRestored,
        ]))
    }

    /// Drops the parked or running sandbox session and every held descriptor.
    pub(super) fn clear_held(&mut self) {
        drop(self.session.take());
        drop(self.resources.take());
        drop(self.overlay.take());
        drop(self.volume.take());
        drop(self.network.take());
        self.prepared_generation = None;
        self.checkpoint_geometry = None;
    }
}
