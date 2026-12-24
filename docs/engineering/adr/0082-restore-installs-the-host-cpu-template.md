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

### Registers a snapshot does not carry

Builds since commit `180503a` refuse a snapshot that names a register outside their own allowlist, so every register added to the list makes those that lack it refuse new snapshots.
Earlier builds have no such check: they hand every register in the section to `KVM_SET_MSRS` and install it if the host's KVM accepts it.

The allowlist was not audited against everything the pinned guest kernels write.
This change examined two registers outside it, `IA32_TSC_AUX` and `IA32_S_CET`, and two more are known to be lost.
What follows about them is reasoned from the kernel configurations and the Linux and KVM sources, and was not observed.

- `IA32_TSC_AUX` holds the processor's number for `rdtscp` and `rdpid`, and came back as zero on every processor.
  Restore now writes the processor's index to it on each one when the installed CPUID has either instruction, which is when the guest kernel writes it.
  The value is exact because the MP table lists the processors in index order and every pinned kernel is built with `CONFIG_NUMA` off.
  A guest kernel with several nodes would need the node number above it.
- `IA32_S_CET` turns indirect branch tracking on in the guest kernel, on a host whose KVM offers that feature to guests.
  It is still lost, so on such a host a restored guest kernel runs without that hardening, although it booted with it.
  The value cannot be derived at restore: the control register that enables the feature also stands for user shadow stacks, and tracking turned on in a kernel that did not use it stops the kernel.
  Capturing it is left to an owner, in [decisions waiting for an owner](README-pending-decisions.md).
- `IA32_TSX_CTRL` turns transactional memory off.
  Every pinned kernel is built with `CONFIG_X86_INTEL_TSX_MODE_OFF` and writes it at boot where KVM offers the register, which is on a host that itself runs with TSX on.
  It comes back at KVM's reset value, so on such a host a restored guest has TSX on again, although its kernel relies on having turned it off against TSX asynchronous abort.
  It is left to an owner in the same decision.
- `IA32_UMWAIT_CONTROL` limits how long `umwait` and `tpause` may wait.
  The kernel writes it on every processor where CPUID offers WAITPKG, which the CPU template does not mask.
  It comes back as zero, which is no limit.

Snapshot compatibility holds both ways.
What a snapshot contains is unchanged: an earlier build restores a snapshot of this build with zero in `IA32_TSC_AUX`, as before, and this build gives the processors of an earlier build's snapshot their numbers.

## Consequences

- A forged state object cannot choose the guest's CPUID.
- The snapshot format, the digests and the set of admitted CPU templates are unchanged.
- A guest from a snapshot captured before the masking resumes with VMX and SVM absent from CPUID, although its kernel read them as present at boot.
- Hypothesis: KVM refuses the control registers of a guest that had turned either extension on, which fails the restore closed.
  This follows from KVM's documented behavior and has not been observed here.
- Hypothesis: the CPUID bits KVM computes at run time, such as OSXSAVE, are recomputed when the later restore steps write the control registers and MSRs.
  This has not been observed here either.
- The MSR allowlist was not audited for registers that belong to nested virtualization either.

Whether the legacy digest should still be accepted at all is an open question, listed in [decisions waiting for an owner](README-pending-decisions.md).

## Evidence

The author of the change reported that two unit tests passed on a synthetic CPUID table: `a_legacy_digest_is_admitted_but_restores_with_nested_virtualization_masked` and `a_digest_of_neither_template_is_refused`.
One test of the section checks passed.
`each_restored_processor_gets_its_own_number_and_no_snapshot_carries_it` checks the value and the condition for `IA32_TSC_AUX`, not the write.

Nothing was run on KVM, so the installation of the template has never been exercised on a live restore.
Before this is accepted, a KVM host must restore a machine with several processors, restore a snapshot captured before the masking on a host that offers nested virtualization, and refuse a state object with `CR4.VMXE` or `EFER.SVME` set.
It must also show `rdtscp` answering each processor's own number after a restore.
