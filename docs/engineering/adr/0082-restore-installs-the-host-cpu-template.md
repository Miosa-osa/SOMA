# 0082 - Restore installs the host's own masked CPU template

Status: Proposed

## Context

A snapshot carries two statements about CPUID: a `cpu_template` digest in its header, and the table `KVM_GET_CPUID2` returned at capture in each `Vcpu` section.
Compatibility compared only the header digest with the host, and restore then installed the table from the section.
A state object with an acceptable header could therefore expose leaves the template masks.

The header digest is no evidence of origin either.
Both digests a host accepts are pure functions of its supported CPUID and the machine contract, so whoever writes a state object can state either.
One of the two is the legacy digest, kept so that snapshots captured before VMX and SVM were masked still restore during a rolling host upgrade.

## Decision

The header digest decides whether a snapshot is admitted, and never what is installed.

- `CertifiedCpuid` in `crates/soma-kvm/src/x86_64/snapshot/profile/certified.rs` reads the host's supported CPUID and derives the current template and the legacy one.
  It admits the snapshot when the header digest matches either, and refuses it with `Incompatibility::CpuTemplate` otherwise.
- Restore installs the current masked template of this host for each processor, as a cold boot does.
  The table inside a section is a record and is never installed.
- A snapshot admitted by the legacy digest is restored with VMX and SVM masked like every other.

`crates/soma-kvm/src/x86_64/snapshot/restore/sections.rs` also refuses, before a VM exists, a section that capture cannot have written: nested state, an MSR outside the allowlist, a TSS or identity-map address other than the contract's, or any interrupt route.

## Consequences

- A forged state object cannot choose the guest's CPUID.
- The snapshot format, the digests and the set of admitted CPU templates are unchanged.
- A guest from a snapshot captured before the masking resumes with VMX and SVM absent from CPUID, although its kernel read them as present at boot.
- Hypothesis: KVM refuses the control registers of a guest that had turned either extension on, which fails the restore closed.
  This follows from KVM's documented behavior and has not been observed here.
- Hypothesis: the CPUID bits KVM computes at run time, such as OSXSAVE, are recomputed when the later restore steps write the control registers and MSRs.
  This has not been observed here either.
- The MSR allowlist was not audited for registers that belong to nested virtualization.

Whether the legacy digest should still be accepted at all is an open question, listed in [decisions waiting for an owner](README-pending-decisions.md).

## Evidence

The author of the change reported that two unit tests passed on a synthetic CPUID table: `a_legacy_digest_is_admitted_but_restores_with_nested_virtualization_masked` and `a_digest_of_neither_template_is_refused`.
One test of the section checks passed.

Nothing was run on KVM, so the installation of the template has never been exercised on a live restore.
Before this is accepted, a KVM host must restore a machine with several processors, restore a snapshot captured before the masking on a host that offers nested virtualization, and refuse a state object with `CR4.VMXE` or `EFER.SVME` set.
