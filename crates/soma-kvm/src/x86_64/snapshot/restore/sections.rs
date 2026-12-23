//! Decoding the manifest sections a restore needs.
//!
//! Every section is decoded into its typed value before any of it reaches a live VM, so a
//! malformed, short, or tampered section is a typed rejection rather than a partially
//! constructed machine.

use super::super::{error::SnapshotError, vcpu};
use crate::snapshot::{
    Digest,
    compatibility::Incompatibility,
    device_state::{DeviceSpecific, DeviceState},
    kvm_state::{
        ClockState, IrqRoutingState, IrqchipState, KvmStateError, PitState, VcpuState, VmState,
    },
    manifest::StateView,
    section::SectionRole,
};
use crate::virtio::{DeviceSet, Slot};
use crate::x86_64::layout::TSS_ADDRESS;

/// Every decoded section a restore needs, in manifest order.
pub(super) struct Sections {
    /// The CPU template digest the header carries, which compatibility matched to this host.
    pub(super) cpu_template: Digest,
    pub(super) vm: VmState,
    /// One decoded record per certified processor, in index order.
    pub(super) vcpus: Vec<VcpuState>,
    pub(super) irqchip: IrqchipState,
    pub(super) routing: IrqRoutingState,
    pub(super) clock: ClockState,
    pub(super) pit: PitState,
    /// One decoded record per present slot, in table order.
    pub(super) devices: Vec<(Slot, DeviceState)>,
}

impl Sections {
    /// Decodes the sections for exactly the slots `devices` says this machine has.
    ///
    /// Compatibility has already refused a manifest whose section set disagrees with that, so a
    /// missing section here is a malformed snapshot rather than a smaller machine.
    ///
    /// Capture writes one platform shape only: the contract's TSS window, no identity-map
    /// override, no owned interrupt routes, no nested state, and allowlisted MSRs. A section
    /// that decodes to anything else did not come from this implementation, and restore would
    /// either install it or silently drop it, so it is refused here before a VM exists.
    pub(super) fn read(
        manifest: StateView<'_>,
        devices: DeviceSet,
        vcpus: u16,
    ) -> Result<Self, SnapshotError> {
        let devices = devices
            .present()
            .map(|slot| {
                let role = super::super::device::role(slot)
                    .ok_or(SnapshotError::DeviceStateNotCanonical(slot))?;
                let state = DeviceState::decode_for_slot(slot.index(), section(manifest, role)?)?;
                Ok((slot, state))
            })
            .collect::<Result<Vec<_>, SnapshotError>>()?;
        let mut states = Vec::with_capacity(usize::from(vcpus));
        for index in 0..vcpus {
            let role = SectionRole::vcpu(index).ok_or(SnapshotError::MissingSection("Vcpu"))?;
            states.push(VcpuState::decode(section(manifest, role)?)?);
        }
        for state in &states {
            if state.nested().is_some() {
                return Err(SnapshotError::NestedStatePresent);
            }
            vcpu::check_msrs(state.msrs())?;
        }
        let vm = VmState::decode(section(manifest, SectionRole::VmState)?)?;
        for (field, value, certified) in [
            ("tss_address", vm.tss_address(), TSS_ADDRESS),
            ("identity_map_address", vm.identity_map_address(), 0),
        ] {
            if value != certified {
                return Err(
                    Incompatibility::MalformedVmState(KvmStateError::InvalidField { field, value })
                        .into(),
                );
            }
        }
        let routing = IrqRoutingState::decode(section(manifest, SectionRole::IrqRouting)?)?;
        if !routing.entries().is_empty() {
            return Err(SnapshotError::KvmState(KvmStateError::TooManyEntries {
                field: "irq routing, which this contract leaves empty",
                count: routing.entries().len(),
            }));
        }
        Ok(Self {
            cpu_template: manifest.header.cpu_template,
            vm,
            vcpus: states,
            irqchip: IrqchipState::decode(section(manifest, SectionRole::Irqchip)?)?,
            routing,
            clock: ClockState::decode(section(manifest, SectionRole::KvmClock)?)?,
            pit: PitState::decode(section(manifest, SectionRole::Pit)?)?,
            devices,
        })
    }
}

pub(super) fn section(manifest: StateView<'_>, role: SectionRole) -> Result<&[u8], SnapshotError> {
    manifest
        .section(role)
        .map(crate::snapshot::section::Section::payload)
        .ok_or(SnapshotError::MissingSection(match role {
            SectionRole::VmState => "VmState",
            SectionRole::Vcpu0 => "Vcpu0",
            SectionRole::Irqchip => "Irqchip",
            SectionRole::IrqRouting => "IrqRouting",
            SectionRole::KvmClock => "KvmClock",
            SectionRole::Pit => "Pit",
            SectionRole::RepairPointMarker => "RepairPointMarker",
            SectionRole::HotplugRegion => "HotplugRegion",
            role if role.vcpu_index().is_some() => "Vcpu",
            _ => "Device",
        }))
}

impl Sections {
    /// The decoded record for one slot, if this machine has it.
    pub(super) fn slot(&self, slot: Slot) -> Option<&DeviceState> {
        self.devices
            .iter()
            .find(|(present, _)| *present == slot)
            .map(|(_, state)| state)
    }
}

/// The placeholder MAC the snapshot carries, or the placeholder a machine with no network
/// device is built with: nothing ever reads it, because there is no device to install it on.
pub(super) fn net_mac(state: Option<&DeviceState>) -> Result<[u8; 6], SnapshotError> {
    match state.map(DeviceState::specific) {
        Some(DeviceSpecific::Net { mac, .. }) => Ok(mac),
        None => Ok([0; 6]),
        Some(_) => Err(SnapshotError::DeviceStateNotCanonical(Slot::Net)),
    }
}

pub(super) fn vsock_cid(state: Option<&DeviceState>) -> Result<u64, SnapshotError> {
    match state.map(DeviceState::specific) {
        Some(DeviceSpecific::Vsock { cid_placeholder }) => Ok(cid_placeholder),
        _ => Err(SnapshotError::DeviceStateNotCanonical(Slot::Vsock)),
    }
}

#[cfg(test)]
mod tests;
