//! The processor number a restored guest reads with `rdtscp` and `rdpid`.
//!
//! No snapshot carries it. A build with the allowlist check refuses a snapshot with a register
//! outside its own list, so capturing one more would make those builds refuse new snapshots
//! (ADR 0082).

use kvm_bindings::{CpuId, kvm_msr_entry};
use kvm_ioctls::VcpuFd;

use super::error::SnapshotError;
use crate::x86_64::tsc;

/// `IA32_TSC_AUX`, the number `rdtscp` and `rdpid` read, where Linux keeps the processor's own.
const MSR_TSC_AUX: u32 = 0xc000_0103;

/// `CPUID.80000001:EDX[27]`, `rdtscp`.
const EXTENDED_EDX_RDTSCP: u32 = 1 << 27;

/// `CPUID.7.0:ECX[22]`, `rdpid`.
const STRUCTURED_ECX_RDPID: u32 = 1 << 22;

/// The `IA32_TSC_AUX` a guest with this CPUID keeps on the processor at `index`, if it keeps one.
///
/// Linux writes it on every processor that has `rdtscp` or `rdpid`, as the processor's number with
/// the node number above it. The number is the index, because the MP table lists the processors in
/// index order, and the node is zero, because every pinned guest kernel is built without NUMA.
fn processor_number(cpuid: &CpuId, index: usize) -> Option<kvm_msr_entry> {
    let readable = cpuid.as_slice().iter().any(|leaf| {
        (leaf.function == 0x8000_0001 && leaf.edx & EXTENDED_EDX_RDTSCP != 0)
            || (leaf.function == 7 && leaf.index == 0 && leaf.ecx & STRUCTURED_ECX_RDPID != 0)
    });
    readable.then_some(kvm_msr_entry {
        index: MSR_TSC_AUX,
        reserved: 0,
        data: index as u64,
    })
}

/// Gives the processor at `index` back the number a snapshot does not carry.
///
/// Without it every processor of a restored machine answers `rdtscp` and `rdpid` as processor 0.
///
/// # Errors
///
/// Returns the KVM failure or a partial MSR write.
pub(super) fn write(vcpu: &VcpuFd, cpuid: &CpuId, index: usize) -> Result<(), SnapshotError> {
    processor_number(cpuid, index).map_or(Ok(()), |entry| tsc::write_msr_entries(vcpu, &[entry]))
}

#[cfg(test)]
mod tests {
    use kvm_bindings::kvm_cpuid_entry2;

    use super::super::vcpu::MSR_ALLOWLIST;
    use super::*;

    fn leaf(function: u32, ecx: u32, edx: u32) -> CpuId {
        CpuId::from_entries(&[kvm_cpuid_entry2 {
            function,
            ecx,
            edx,
            ..kvm_cpuid_entry2::default()
        }])
        .unwrap()
    }

    /// The number is stated at restore and never captured, because the builds that check the
    /// allowlist and do not list the register refuse a snapshot that carries it.
    #[test]
    fn each_restored_processor_gets_its_own_number_and_no_snapshot_carries_it() {
        for cpuid in [
            leaf(0x8000_0001, 0, EXTENDED_EDX_RDTSCP),
            leaf(7, STRUCTURED_ECX_RDPID, 0),
        ] {
            for index in [0, 1, 7] {
                let entry = processor_number(&cpuid, index).unwrap();
                assert_eq!((entry.index, entry.data), (0xc000_0103, index as u64));
            }
        }
        let neither = leaf(0x8000_0001, STRUCTURED_ECX_RDPID, 0);
        assert!(processor_number(&neither, 1).is_none());
        assert!(!MSR_ALLOWLIST.contains(&MSR_TSC_AUX));
    }
}
