use soma_kvm::DeviceSet;

use super::artifacts::Sha256Digest;

/// The memory-slot layout version the `x86_64` machine contract fixes.
///
/// Version 1 is guest RAM in slot 0 and the dedicated non-snapshot launch page in slot 1.
pub const MEMORY_SLOT_LAYOUT_VERSION: u16 = 1;

/// The memory-slot layout version of a machine whose RAM is split around the MMIO hole.
///
/// It restates `soma_kvm::memory_layout::SPLIT_LAYOUT_VERSION`; a test binds the two values.
pub const MEMORY_SLOT_LAYOUT_VERSION_V2: u16 = 2;

/// The launch-page layout version the guest protocol fixes.
///
/// This restates `soma_guest::LAUNCH_PAGE_SCHEMA_VERSION`; a test binds the two values, and a
/// Generation built for another schema is rejected by compatibility verification.
pub const LAUNCH_PAGE_LAYOUT_VERSION: u16 = 3;

/// The repair-policy version the readiness contract fixes.
pub const REPAIR_POLICY_VERSION: u16 = 1;

/// The snapshot format version certification will bind.
pub const SNAPSHOT_FORMAT_VERSION: u16 = 2;

/// The snapshot capture-point version certification will bind.
pub const SNAPSHOT_CAPTURE_POINT_VERSION: u16 = 1;

/// One versioned contract identity bound into the Generation manifest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContractBinding {
    /// The contract version number.
    pub version: u16,
    /// The SHA-256 digest of the canonical contract statement.
    pub digest: Sha256Digest,
}

impl ContractBinding {
    fn of(version: u16, statement: &[u8]) -> Self {
        Self {
            version,
            digest: Sha256Digest::of(statement),
        }
    }
}

mod statements;

pub use statements::{
    MACHINE_CONTRACT_V1, MACHINE_CONTRACT_V2, MACHINE_CONTRACT_V3, MACHINE_CONTRACT_V4,
    MACHINE_CONTRACT_V5, MACHINE_CONTRACT_V6, MACHINE_CONTRACT_V7,
};

/// The header every device-contract statement opens with, before its present slots.
const DEVICE_CONTRACT_HEADER: &str = "soma-minimal-device-surface-v1\n\
transport=virtio-mmio version=2 magic=0x74726976 features=VIRTIO_F_VERSION_1 queues=split\n\
irqchip=in-kernel ioapic edge-triggered no-shared-gsi\n";
/// The trailer, listing what version 1 has no device for at all.
const DEVICE_CONTRACT_TRAILER: &str =
    "excluded=pci,pcie,msi,msix,iommu,packed-ring,vhost,console,balloon,memory,fs,scsi,hotplug\n";
/// The trailer of a machine that declared the memory device: memory is no longer excluded, and
/// hotplug is exactly the plugging that device does.
const DEVICE_CONTRACT_TRAILER_WITH_MEM: &str =
    "excluded=pci,pcie,msi,msix,iommu,packed-ring,vhost,console,balloon,fs,scsi\n";
/// One line per slot, in table order; a Generation states only the slots it has.
const DEVICE_CONTRACT_SLOTS: [&str; 11] = [
    "slot0 mmio=0xd0000000-0xd0000fff gsi=5 device=block id=2 role=immutable-root \
queues=request:256\n",
    "slot1 mmio=0xd0001000-0xd0001fff gsi=6 device=block id=2 role=writable-overlay \
queues=request:256\n",
    "slot2 mmio=0xd0002000-0xd0002fff gsi=7 device=net id=1 queues=receive:256,transmit:256\n",
    "slot3 mmio=0xd0003000-0xd0003fff gsi=8 device=vsock id=19 \
queues=receive:256,transmit:256,event:64\n",
    "slot4 mmio=0xd0004000-0xd0004fff gsi=9 device=entropy id=4 queues=request:64\n",
    "slot5 mmio=0xd0005000-0xd0005fff gsi=10 device=mem id=24 queues=request:16\n",
    "slot6 mmio=0xd0006000-0xd0006fff gsi=11 device=block id=2 role=durable-volume \
queues=request:256\n",
    "slot7 mmio=0xd0007000-0xd0007fff gsi=12 device=block id=2 role=extra-volume-0 \
queues=request:256\n",
    "slot8 mmio=0xd0008000-0xd0008fff gsi=13 device=block id=2 role=extra-volume-1 \
queues=request:256\n",
    "slot9 mmio=0xd0009000-0xd0009fff gsi=14 device=block id=2 role=extra-volume-2 \
queues=request:256\n",
    "slot10 mmio=0xd000a000-0xd000afff gsi=15 device=block id=2 role=extra-volume-3 \
queues=request:256\n",
];

/// The canonical device-contract statement of one device set; its digest refuses any other machine.
#[must_use]
pub fn device_contract_statement(devices: DeviceSet) -> Vec<u8> {
    let mut statement = String::from(DEVICE_CONTRACT_HEADER);
    for slot in devices.present() {
        statement.push_str(DEVICE_CONTRACT_SLOTS[usize::from(slot.index())]);
    }
    statement.push_str(if devices.mem() {
        DEVICE_CONTRACT_TRAILER_WITH_MEM
    } else {
        DEVICE_CONTRACT_TRAILER
    });
    statement.into_bytes()
}

/// The canonical statement of CPU template v1.
///
/// Ticket-level CPUID and MSR masks are not yet defined, so version 1 binds only the
/// selection rule; changing the rule or defining masks requires a new version.
pub const CPU_TEMPLATE_V1: &[u8] = b"soma-cpu-template-v1\n\
source=KVM_GET_SUPPORTED_CPUID apply=KVM_SET_CPUID2 vcpu=1\n\
masks=undefined-pending-ticket status=declaration-only\n";

/// The fixed readiness command executed after authenticated repair.
pub const READINESS_COMMAND: &[u8] = b"/proc/self/exe --soma-ready-probe-v1";

/// Returns the machine contract v1 binding.
#[must_use]
pub fn machine_contract_v1() -> ContractBinding {
    ContractBinding::of(1, MACHINE_CONTRACT_V1)
}

/// Returns the machine contract v2 binding.
#[must_use]
pub fn machine_contract_v2() -> ContractBinding {
    ContractBinding::of(2, MACHINE_CONTRACT_V2)
}

/// Returns the machine contract v3 binding.
#[must_use]
pub fn machine_contract_v3() -> ContractBinding {
    ContractBinding::of(3, MACHINE_CONTRACT_V3)
}

/// Returns the machine contract binding for one version, or `None` for a version this compiler
/// does not build.
///
/// Verification compares the manifest's binding against the one this returns for the version the
/// manifest itself declares, so an unknown version fails closed rather than silently matching
/// some other contract, and version 1 stays exactly the binding it has always been.
#[must_use]
pub fn machine_contract_for(version: u16) -> Option<ContractBinding> {
    match version {
        1 => Some(machine_contract_v1()),
        2 => Some(machine_contract_v2()),
        3 => Some(machine_contract_v3()),
        4 => Some(ContractBinding::of(4, MACHINE_CONTRACT_V4)),
        5 => Some(ContractBinding::of(5, MACHINE_CONTRACT_V5)),
        6 => Some(ContractBinding::of(6, MACHINE_CONTRACT_V6)),
        7 => Some(ContractBinding::of(7, MACHINE_CONTRACT_V7)),
        _ => None,
    }
}

/// Returns the device contract v1 binding for one device set.
#[must_use]
pub fn device_contract_v1(devices: DeviceSet) -> ContractBinding {
    ContractBinding::of(1, &device_contract_statement(devices))
}

/// Returns the CPU template v1 binding.
#[must_use]
pub fn cpu_template_v1() -> ContractBinding {
    ContractBinding::of(1, CPU_TEMPLATE_V1)
}

/// Returns the complete generated kernel command line for Generation profile v1.
///
/// Every field is fixed and ordered; no caller text participates. It is composed by the machine
/// layer rather than restated here, because the manifest binds the line the machine will
/// actually boot with and a second spelling of it could only ever drift from the first.
#[must_use]
pub fn kernel_command_line_v1(devices: DeviceSet) -> Vec<u8> {
    soma_kvm::generation_command_line(devices).into_bytes()
}

/// Returns the complete generated kernel command line for machine contract v2.
#[must_use]
pub fn kernel_command_line_v2(devices: DeviceSet) -> Vec<u8> {
    soma_kvm::generation_command_line_for(devices, soma_kvm::MachineContract::V2).into_bytes()
}

/// Returns the complete generated kernel command line for one machine contract version, or
/// `None` for a version this compiler does not build.
#[must_use]
pub fn kernel_command_line_for(devices: DeviceSet, version: u16) -> Option<Vec<u8>> {
    let contract = soma_kvm::MachineContract::from_version(version)?;
    Some(soma_kvm::generation_command_line_for(devices, contract).into_bytes())
}

/// The memory-slot layout version one guest RAM size produces.
///
/// A machine at or below the MMIO boundary is the version 1 single-range layout whatever
/// contract built it; a larger one is split, and a Generation binds which of the two it is
/// rather than leaving a restore to infer it.
#[must_use]
pub fn memory_slot_layout_version(memory_bytes: u64) -> u16 {
    soma_kvm::memory_layout::GuestLayout::new(memory_bytes)
        .map_or(MEMORY_SLOT_LAYOUT_VERSION, |layout| {
            layout.slot_layout_version()
        })
}

/// Returns the digest of the fixed readiness command bytes.
#[must_use]
pub fn readiness_command_digest() -> Sha256Digest {
    Sha256Digest::of(READINESS_COMMAND)
}

mod legacy;

pub(crate) use legacy::{legacy_kernel_command_line_for, legacy_machine_contract_for};

#[cfg(test)]
mod tests;
