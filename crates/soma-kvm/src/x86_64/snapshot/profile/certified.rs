//! The CPUID a restore installs: the masked template of this host, never the section's.
//!
//! A snapshot's `Vcpu` sections carry the table `KVM_GET_CPUID2` returned at capture, but only
//! the header's `cpu_template` digest is compared with the host. Installing the section's table
//! would let a state object with a matching header expose leaves the template masks, so restore
//! derives the table again from this host and installs that. The section's copy is a record.
//!
//! The header digest is not evidence of where a snapshot came from. Both digests a host accepts
//! are pure functions of its `KVM_GET_SUPPORTED_CPUID` and the contract, so whoever writes a
//! state object can state either. The legacy digest therefore only admits a snapshot; it never
//! selects what is installed. A snapshot captured before VMX and SVM were masked is restored
//! with them masked, like every other. The two templates differ in those two bits alone, and a
//! guest that had turned either extension on is refused by KVM when its control registers are
//! written, which fails the restore closed.

use kvm_bindings::{CpuId, KVM_MAX_CPUID_ENTRIES};
use kvm_ioctls::Kvm;

use super::super::error::SnapshotError;
use super::legacy::hash_cpu_template;
use crate::snapshot::{Digest, compatibility::Incompatibility};
use crate::x86_64::{
    cpuid,
    error::{MachineError, Phase},
};

/// The host's supported CPUID, admitted for a snapshot whose header digest this host accepts.
pub(in crate::x86_64::snapshot) struct CertifiedCpuid {
    supported: CpuId,
    machine: cpuid::GuestMachine,
}

impl CertifiedCpuid {
    /// Admits the snapshot when its header digest is one this host accepts.
    ///
    /// # Errors
    ///
    /// Returns the KVM or template failure, or [`Incompatibility::CpuTemplate`] when neither
    /// the current nor the legacy template of this host has the certified digest.
    pub(in crate::x86_64::snapshot) fn select(
        kvm: &Kvm,
        machine: cpuid::GuestMachine,
        certified: Digest,
    ) -> Result<Self, SnapshotError> {
        let supported = kvm
            .get_supported_cpuid(KVM_MAX_CPUID_ENTRIES)
            .map_err(|error| SnapshotError::ioctl("KVM_GET_SUPPORTED_CPUID", error))?;
        Self::admit(supported, machine, certified)
    }

    /// Admits `certified` against the templates derived from `supported`.
    fn admit(
        supported: CpuId,
        machine: cpuid::GuestMachine,
        certified: Digest,
    ) -> Result<Self, SnapshotError> {
        let admitted = Self { supported, machine };
        let current = hash_cpu_template(&admitted.for_vcpu(0)?, machine.contract())?;
        if current == certified {
            return Ok(admitted);
        }
        // The rolling-upgrade bridge: the digest of the template before nested virtualization
        // was masked is still accepted, and only accepted. `for_vcpu` does not consult it.
        let mut legacy = admitted.supported.clone();
        cpuid::apply_legacy_template(&mut legacy, 0, machine)?;
        if hash_cpu_template(&legacy, machine.contract())? == certified {
            return Ok(admitted);
        }
        Err(SnapshotError::Incompatible(Incompatibility::CpuTemplate {
            expected: current,
            actual: certified,
        }))
    }

    /// The masked template stated for the processor at `index`, as a cold boot installs it.
    ///
    /// # Errors
    ///
    /// Returns the template rejection, or the refusal of an index beyond the APIC identifier.
    pub(in crate::x86_64::snapshot) fn for_vcpu(
        &self,
        index: usize,
    ) -> Result<CpuId, SnapshotError> {
        let apic_id = u8::try_from(index).map_err(|_| {
            MachineError::invalid(
                Phase::Restore,
                "the vCPU index does not fit the APIC identifier field",
            )
        })?;
        let mut template = self.supported.clone();
        cpuid::apply_template(&mut template, apic_id, self.machine)?;
        Ok(template)
    }
}

#[cfg(test)]
mod tests {
    use kvm_bindings::kvm_cpuid_entry2;

    use super::*;
    use crate::contract::MachineContract;

    const VMX: u32 = 1 << 5;
    const SVM: u32 = 1 << 2;

    fn entry(function: u32, ebx: u32, ecx: u32, edx: u32) -> kvm_cpuid_entry2 {
        kvm_cpuid_entry2 {
            function,
            ebx,
            ecx,
            edx,
            ..kvm_cpuid_entry2::default()
        }
    }

    /// A host whose KVM advertises nested virtualization on both vendors' leaves.
    fn nested_capable_host() -> CpuId {
        CpuId::from_entries(&[
            entry(0x1, 0, VMX | 0x0001_0001, 0),
            entry(0x4000_0000, 0x4b4d_564b, 0x564b_4d56, 0x0000_004d),
            entry(0x8000_0001, 0, SVM | 0x0000_0021, 0),
        ])
        .unwrap()
    }

    fn machine() -> cpuid::GuestMachine {
        cpuid::GuestMachine::new(MachineContract::V7, 2)
    }

    fn nested_bits(template: &CpuId) -> u32 {
        template
            .as_slice()
            .iter()
            .map(|leaf| match leaf.function {
                0x1 => leaf.ecx & VMX,
                0x8000_0001 => leaf.ecx & SVM,
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn a_legacy_digest_is_admitted_but_restores_with_nested_virtualization_masked() {
        let mut legacy = nested_capable_host();
        cpuid::apply_legacy_template(&mut legacy, 0, machine()).unwrap();
        assert_ne!(
            nested_bits(&legacy),
            0,
            "the fixture's legacy template is unmasked"
        );
        let legacy_digest = hash_cpu_template(&legacy, MachineContract::V7).unwrap();

        let admitted = CertifiedCpuid::admit(nested_capable_host(), machine(), legacy_digest)
            .expect("the rolling-upgrade bridge still admits the legacy digest");
        for index in 0..2 {
            let installed = admitted.for_vcpu(index).unwrap();
            assert_eq!(nested_bits(&installed), 0, "VMX and SVM stay masked");
        }
    }

    #[test]
    fn a_digest_of_neither_template_is_refused() {
        let refused =
            CertifiedCpuid::admit(nested_capable_host(), machine(), Digest::of(b"forged"));
        assert!(matches!(
            refused,
            Err(SnapshotError::Incompatible(
                Incompatibility::CpuTemplate { .. }
            ))
        ));
    }
}
