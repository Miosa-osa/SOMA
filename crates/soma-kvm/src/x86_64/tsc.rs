//! Multi-vCPU TSC offset synchronization over `KVM_VCPU_TSC_CTRL` / `KVM_VCPU_TSC_OFFSET`.
//!
//! Linux KVM tracks per-vCPU TSC offsets independently whenever userspace writes distinct
//! `IA32_TSC` values across vCPUs or pauses between vCPU creations. Copying vCPU 0's exact
//! 64-bit `KVM_VCPU_TSC_OFFSET` to every secondary vCPU eliminates cross-vCPU TSC skew to
//! the single cycle and keeps KVM's master clock active.

use std::os::fd::AsRawFd as _;

use kvm_bindings::{
    CpuId, KVM_VCPU_TSC_CTRL, KVM_VCPU_TSC_OFFSET, Msrs, kvm_device_attr, kvm_msr_entry,
};
use kvm_ioctls::VcpuFd;

use super::error::{MachineError, MachineErrorKind, Phase};
use super::snapshot::SnapshotError;
use crate::snapshot::kvm_state::{MsrEntries, VcpuState};

#[cfg(test)]
mod tests;

/// `IA32_TSC`, the architectural timestamp counter MSR.
pub(crate) const MSR_IA32_TSC: u32 = 0x0000_0010;
/// `IA32_TSC_ADJUST`, the architectural per-CPU TSC adjustment MSR.
pub(crate) const MSR_IA32_TSC_ADJUST: u32 = 0x0000_003b;

const KVMIO: u32 = 0xAE;
const IOC_WRITE: u32 = 1 << 30;
const DEVICE_ATTR_SIZE: u32 = 24;

const _: () = assert!(std::mem::size_of::<kvm_device_attr>() == DEVICE_ATTR_SIZE as usize);

const fn kvm_iow(nr: u32, size: u32) -> u32 {
    IOC_WRITE | (size << 16) | (KVMIO << 8) | nr
}

const fn kvm_set_device_attr_request() -> u32 {
    kvm_iow(0xe1, DEVICE_ATTR_SIZE)
}

const fn kvm_get_device_attr_request() -> u32 {
    kvm_iow(0xe2, DEVICE_ATTR_SIZE)
}

/// Returns `true` when `errno` indicates the host kernel does not implement
/// `KVM_VCPU_TSC_CTRL` / `KVM_VCPU_TSC_OFFSET`.
#[must_use]
pub(crate) const fn is_unsupported_device_attr(errno: i32) -> bool {
    errno == libc::ENXIO || errno == libc::ENOTTY
}

/// Reads a vCPU's exact KVM TSC offset via `KVM_GET_DEVICE_ATTR`.
///
/// Returns `Ok(None)` when the kernel returns `ENXIO` or `ENOTTY`, signaling that callers
/// should fall back to synchronized `IA32_TSC` MSR restoration.
///
/// # Errors
///
/// Returns the raw OS `errno` for any unexpected `KVM_GET_DEVICE_ATTR` failure.
pub(crate) fn read_tsc_offset(vcpu: &VcpuFd) -> Result<Option<u64>, i32> {
    let mut offset: u64 = 0;
    let addr =
        u64::try_from(std::ptr::from_mut(&mut offset).addr()).map_err(|_| libc::EOVERFLOW)?;
    let mut attr = kvm_device_attr {
        flags: 0,
        group: KVM_VCPU_TSC_CTRL,
        attr: u64::from(KVM_VCPU_TSC_OFFSET),
        addr,
    };
    match vcpu_device_attr_ioctl(vcpu, kvm_get_device_attr_request(), &mut attr) {
        Ok(()) => Ok(Some(offset)),
        Err(errno) if is_unsupported_device_attr(errno) => Ok(None),
        Err(errno) => Err(errno),
    }
}

/// Installs an exact KVM TSC offset on `vcpu` via `KVM_SET_DEVICE_ATTR`.
///
/// Returns `Ok(false)` when the kernel returns `ENXIO` or `ENOTTY`.
///
/// # Errors
///
/// Returns the raw OS `errno` for any unexpected `KVM_SET_DEVICE_ATTR` failure.
pub(crate) fn write_tsc_offset(vcpu: &VcpuFd, offset: u64) -> Result<bool, i32> {
    let addr = u64::try_from(std::ptr::from_ref(&offset).addr()).map_err(|_| libc::EOVERFLOW)?;
    let mut attr = kvm_device_attr {
        flags: 0,
        group: KVM_VCPU_TSC_CTRL,
        attr: u64::from(KVM_VCPU_TSC_OFFSET),
        addr,
    };
    match vcpu_device_attr_ioctl(vcpu, kvm_set_device_attr_request(), &mut attr) {
        Ok(()) => Ok(true),
        Err(errno) if is_unsupported_device_attr(errno) => Ok(false),
        Err(errno) => Err(errno),
    }
}

/// Synchronizes `KVM_VCPU_TSC_OFFSET` across all cold-booted vCPUs after every vCPU exists.
///
/// Re-applies vCPU 0's offset to every vCPU in index order so KVM anchors `last_tsc_offset`
/// and matches every application processor to the exact same cycle offset.
///
/// # Errors
///
/// Returns a [`MachineError`] in [`Phase::Regs`] on any unexpected device-attribute ioctl error.
pub(crate) fn sync_boot_vcpus(vcpus: &[VcpuFd]) -> Result<(), MachineError> {
    let Some(first) = vcpus.first() else {
        return Ok(());
    };
    if vcpus.len() <= 1 {
        return Ok(());
    }
    let Some(offset) = read_tsc_offset(first)
        .map_err(|errno| MachineError::new(Phase::Regs, MachineErrorKind::Os(errno)))?
    else {
        return Ok(());
    };
    for vcpu in vcpus {
        let applied = write_tsc_offset(vcpu, offset)
            .map_err(|errno| MachineError::new(Phase::Regs, MachineErrorKind::Os(errno)))?;
        if !applied {
            return Ok(());
        }
    }
    Ok(())
}

/// Returns the captured value of `msr_index`, if present in `msrs`.
#[must_use]
pub(crate) fn msr_value(msrs: &MsrEntries, msr_index: u32) -> Option<u64> {
    msrs.entries()
        .iter()
        .find(|entry| entry.index == msr_index)
        .map(|entry| entry.value)
}

/// Builds the `KVM_SET_MSRS` entry table for a secondary vCPU (`index > 0`).
///
/// Drops `IA32_TSC` (`0x10`) so `KVM_SET_MSRS` does not invoke KVM's per-vCPU TSC
/// synchronization heuristic against a skewed per-vCPU capture timestamp. When vCPU 0
/// carried `IA32_TSC_ADJUST` (`0x3b`), aligns the secondary vCPU's `IA32_TSC_ADJUST` to
/// vCPU 0's value before the caller installs the synchronized `KVM_VCPU_TSC_OFFSET`.
#[must_use]
pub(crate) fn secondary_msr_entries(
    msrs: &MsrEntries,
    vcpu0_tsc_adjust: Option<u64>,
) -> Vec<kvm_msr_entry> {
    msrs.entries()
        .iter()
        .filter(|entry| entry.index != MSR_IA32_TSC)
        .map(|entry| {
            let data = if entry.index == MSR_IA32_TSC_ADJUST {
                vcpu0_tsc_adjust.unwrap_or(entry.value)
            } else {
                entry.value
            };
            kvm_msr_entry {
                index: entry.index,
                reserved: 0,
                data,
            }
        })
        .collect()
}

/// Installs CPUID and all non-`IA32_TSC` allowlisted MSRs for a secondary vCPU (`index > 0`),
/// aligning `IA32_TSC_ADJUST` with vCPU 0 before `KVM_VCPU_TSC_OFFSET` is applied.
///
/// `cpuid` is the certified template this host derived for the processor, not the table the
/// snapshot section carries, and the caller has already refused a section whose MSR table
/// names a register outside the allowlist.
///
/// # Errors
///
/// Returns the KVM failure or a partial MSR write.
pub(crate) fn write_secondary_configuration(
    vcpu: &VcpuFd,
    cpuid: &CpuId,
    state: &VcpuState,
    vcpu0_tsc_adjust: Option<u64>,
) -> Result<(), SnapshotError> {
    vcpu.set_cpuid2(cpuid)
        .map_err(|error| SnapshotError::Ioctl {
            operation: "KVM_SET_CPUID2",
            errno: error.errno(),
        })?;
    let entries = secondary_msr_entries(state.msrs(), vcpu0_tsc_adjust);
    if entries.is_empty() {
        return Ok(());
    }
    write_msr_entries(vcpu, &entries)
}

/// Writes `IA32_TSC` alone as a fallback when `KVM_VCPU_TSC_CTRL` is unavailable.
///
/// # Errors
///
/// Returns the KVM failure or a partial MSR write.
pub(crate) fn write_tsc_msr(vcpu: &VcpuFd, value: u64) -> Result<(), SnapshotError> {
    write_msr_entries(
        vcpu,
        &[kvm_msr_entry {
            index: MSR_IA32_TSC,
            reserved: 0,
            data: value,
        }],
    )
}

/// Writes a slice of MSR entries and verifies KVM applied every entry.
pub(crate) fn write_msr_entries(
    vcpu: &VcpuFd,
    entries: &[kvm_msr_entry],
) -> Result<(), SnapshotError> {
    let msrs = Msrs::from_entries(entries).map_err(|_| SnapshotError::PartialTable {
        operation: "KVM_SET_MSRS",
        expected: entries.len(),
        actual: 0,
    })?;
    let written = vcpu.set_msrs(&msrs).map_err(|error| SnapshotError::Ioctl {
        operation: "KVM_SET_MSRS",
        errno: error.errno(),
    })?;
    if written == entries.len() {
        Ok(())
    } else {
        Err(SnapshotError::PartialTable {
            operation: "KVM_SET_MSRS",
            expected: entries.len(),
            actual: written,
        })
    }
}

#[allow(unsafe_code)]
fn vcpu_device_attr_ioctl(
    vcpu: &VcpuFd,
    request: u32,
    attr: &mut kvm_device_attr,
) -> Result<(), i32> {
    #[cfg(target_env = "musl")]
    let code = i32::try_from(request).map_err(|_| libc::EINVAL)?;
    #[cfg(not(target_env = "musl"))]
    let code = libc::c_ulong::from(request);
    // SAFETY: The calling thread exclusively owns `vcpu` outside `KVM_RUN`. `attr` is a valid
    // `kvm_device_attr` whose `addr` points to a stack-local `u64` that outlives this
    // synchronous ioctl. Both `KVM_GET_DEVICE_ATTR` and `KVM_SET_DEVICE_ATTR` are `_IOW`
    // requests carrying `size_of::<kvm_device_attr>()` bytes.
    let result = unsafe { libc::ioctl(vcpu.as_raw_fd(), code, std::ptr::from_mut(attr)) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}
