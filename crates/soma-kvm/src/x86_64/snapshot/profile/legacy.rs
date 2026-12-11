//! Backwards-compatible legacy snapshot digests for rolling host upgrades.
//!
//! Covers two rolling-upgrade compatibility bridges while new captures bind the current digests:
//! - Snapshots captured while `clocksource=kvm-clock` was appended after `cryptomgr.notests`.
//! - Snapshots captured before guest CPUID masked host VMX/SVM nested virtualization bits.

use kvm_bindings::{CpuId, KVM_MAX_CPUID_ENTRIES};
use kvm_ioctls::Kvm;

use crate::contract::MachineContract;
use crate::snapshot::{Digest, Hasher, kvm_state::CpuidEntries};
use crate::virtio::DeviceSet;
use crate::x86_64::{cmdline, cpuid, launch_page, layout};

use super::super::error::SnapshotError;
use super::contract_domain;

const BASE_ANCHOR: &str = "cryptomgr.notests";
const KVM_CLOCK_ARGUMENT: &str = " clocksource=kvm-clock";

/// Hashes one filtered CPUID template under its versioned contract domain.
pub(super) fn hash_cpu_template(
    template: &CpuId,
    contract: MachineContract,
) -> Result<Digest, SnapshotError> {
    let entries = CpuidEntries::try_from(template)?;
    let mut hasher = Hasher::new();
    hasher.update(match contract {
        MachineContract::V1 => b"SOMA-cpu-template-v1\0".as_slice(),
        MachineContract::V2 => b"SOMA-cpu-template-v2\0".as_slice(),
        MachineContract::V3 => b"SOMA-cpu-template-v3\0".as_slice(),
        MachineContract::V4 => b"SOMA-cpu-template-v4\0".as_slice(),
        MachineContract::V5 => b"SOMA-cpu-template-v5\0".as_slice(),
        MachineContract::V6 => b"SOMA-cpu-template-v6\0".as_slice(),
        MachineContract::V7 => b"SOMA-cpu-template-v7\0".as_slice(),
    });
    for entry in entries.entries() {
        for word in [
            entry.function,
            entry.index,
            entry.flags,
            entry.eax,
            entry.ebx,
            entry.ecx,
            entry.edx,
        ] {
            hasher.update(&word.to_be_bytes());
        }
    }
    Ok(hasher.finish())
}

/// Digest of the legacy `clocksource=kvm-clock` machine contract for `contract` and `devices`.
#[must_use]
pub(super) fn legacy_machine_contract(
    contract: MachineContract,
    devices: DeviceSet,
) -> Option<Digest> {
    let current = cmdline::compose_generation_for(devices, contract);
    let (head, tail) = current.split_once(BASE_ANCHOR)?;
    let mut legacy_cmdline = String::with_capacity(current.len() + KVM_CLOCK_ARGUMENT.len());
    legacy_cmdline.push_str(head);
    legacy_cmdline.push_str(BASE_ANCHOR);
    legacy_cmdline.push_str(KVM_CLOCK_ARGUMENT);
    legacy_cmdline.push_str(tail);

    let mut hasher = Hasher::new();
    hasher.update(contract_domain(contract));
    for value in [
        layout::TSS_ADDRESS,
        layout::START_INFO_ADDRESS,
        layout::MEMMAP_ADDRESS,
        layout::MODULE_ADDRESS,
        layout::CMDLINE_ADDRESS,
        layout::KERNEL_START,
        launch_page::LAUNCH_PAGE_GPA,
        u64::from(launch_page::LAUNCH_PAGE_SLOT),
    ] {
        hasher.update(&value.to_be_bytes());
    }
    if contract.writes_mp_table() {
        hasher.update(&crate::mptable::MP_TABLE_ADDRESS.to_be_bytes());
    }
    hasher.update(legacy_cmdline.as_bytes());
    Some(hasher.finish())
}

/// Digest of the pre-VMX/SVM-masking CPU template on hosts whose KVM advertises nested
/// virtualization.
pub(super) fn legacy_cpu_template(
    kvm: &Kvm,
    machine: cpuid::GuestMachine,
) -> Result<Option<Digest>, SnapshotError> {
    let mut template = kvm
        .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
        .map_err(|error| SnapshotError::ioctl("KVM_GET_SUPPORTED_CPUID", error))?;
    cpuid::apply_legacy_template(&mut template, 0, machine)?;
    Ok(Some(hash_cpu_template(&template, machine.contract())?))
}
