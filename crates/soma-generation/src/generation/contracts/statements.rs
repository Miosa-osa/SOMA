//! Canonical machine-readable statements for each `x86_64` machine contract version.
//!
//! The SHA-256 digest of these exact bytes, rather than prose documentation, is what a Generation
//! manifest binds. Never alter an existing version's bytes; append a new version instead.

/// The canonical machine-readable statement of `x86_64` machine contract v1.
///
/// The digest of these bytes, rather than of the prose document, is what the manifest binds.
pub const MACHINE_CONTRACT_V1: &[u8] = b"soma-x86_64-machine-contract-v1\n\
boot=pvh-direct elf=ET_EXEC note=XEN_ELFNOTE_PHYS32_ENTRY\n\
vcpu=1 ram-min=134217728 ram-max=3221225472 ram-step=4096\n\
start-info=0x6000 memmap=0x7000 modules=0x8000 cmdline=0x9000 cmdline-max=8191\n\
low-reserved=0x0-0x5fff workspace=0xb000-0x9ffff legacy-hole=0xa0000-0xfffff\n\
loader-gap=0x100000-0xffffff kernel-min-paddr=0x1000000 physical-start=0x1000000\n\
initramfs=top-down-page-aligned modules-max=1\n\
base-cmdline=console=ttyS0 reboot=k panic=1 nomodule random.trust_cpu=off pci=off acpi=off noapic cryptomgr.notests clocksource=kvm-clock\n";

/// The canonical machine-readable statement of `x86_64` machine contract v2.
///
/// It extends version 1 with three things and changes nothing else: up to eight vCPUs, a
/// sixteen-gigabyte ceiling, and the place an Intel MP table lives. The MP table is what the
/// kernel uses to find its application processors, because the version 2 command line drops
/// `noapic` and still boots with ACPI off, so there is no MADT to read instead. The statement
/// also records the address split that keeps guest RAM clear of the fixed MMIO window and the
/// TSS page once RAM passes three gigabytes: the low range ends below the window and the
/// remainder is placed above the four-gigabyte boundary, leaving the window in a hole.
///
/// The digest of these bytes, rather than of the prose document, is what the manifest binds.
pub const MACHINE_CONTRACT_V2: &[u8] = b"soma-x86_64-machine-contract-v2\n\
boot=pvh-direct elf=ET_EXEC note=XEN_ELFNOTE_PHYS32_ENTRY\n\
vcpu=1-8 ram-min=134217728 ram-max=17179869184 ram-step=4096\n\
ram-split=low:0x0-0xc0000000 mmio-hole:0xc0000000-0x100000000 high:0x100000000-above\n\
start-info=0x6000 memmap=0x7000 modules=0x8000 cmdline=0x9000 cmdline-max=8191\n\
mptable=0xf0000 mptable-max=1024 lapic=0xfee00000 ioapic=0xfec00000\n\
low-reserved=0x0-0x5fff workspace=0xb000-0x9ffff legacy-hole=0xa0000-0xfffff\n\
loader-gap=0x100000-0xffffff kernel-min-paddr=0x1000000 physical-start=0x1000000\n\
initramfs=top-down-page-aligned modules-max=1\n\
base-cmdline=console=ttyS0 reboot=k panic=1 nomodule random.trust_cpu=off pci=off acpi=off cryptomgr.notests clocksource=kvm-clock\n";

/// The canonical machine-readable statement of `x86_64` machine contract v3.
///
/// Version 2 plus one device: a virtio-mem device in the device set's memory slot (slot 5), so a
/// running machine's memory can be plugged and unplugged live. Everything version 2 states is
/// restated unchanged, because a machine of this version is version 2 with that one addition.
/// The device is declared on the kernel command line by the device set like every other slot,
/// and the guest must online hotplugged memory without userspace help.
///
/// The digest of these bytes, rather than of the prose document, is what the manifest binds.
pub const MACHINE_CONTRACT_V3: &[u8] = b"soma-x86_64-machine-contract-v3\n\
boot=pvh-direct elf=ET_EXEC note=XEN_ELFNOTE_PHYS32_ENTRY\n\
vcpu=1-8 ram-min=134217728 ram-max=17179869184 ram-step=4096\n\
ram-split=low:0x0-0xc0000000 mmio-hole:0xc0000000-0x100000000 high:0x100000000-above\n\
start-info=0x6000 memmap=0x7000 modules=0x8000 cmdline=0x9000 cmdline-max=8191\n\
mptable=0xf0000 mptable-max=1024 lapic=0xfee00000 ioapic=0xfec00000\n\
low-reserved=0x0-0x5fff workspace=0xb000-0x9ffff legacy-hole=0xa0000-0xfffff\n\
loader-gap=0x100000-0xffffff kernel-min-paddr=0x1000000 physical-start=0x1000000\n\
initramfs=top-down-page-aligned modules-max=1\n\
mem-device=virtio-mem slot=5 hotplug=online-movable declared-by=device-set\n\
base-cmdline=console=ttyS0 reboot=k panic=1 nomodule random.trust_cpu=off pci=off acpi=off cryptomgr.notests clocksource=kvm-clock\n";

/// The fixed-memory `x86_64` machine contract with up to sixteen processors.
pub const MACHINE_CONTRACT_V4: &[u8] = b"soma-x86_64-machine-contract-v4\n\
boot=pvh-direct elf=ET_EXEC note=XEN_ELFNOTE_PHYS32_ENTRY\n\
vcpu=1-16 ram-min=134217728 ram-max=17179869184 ram-step=4096\n\
ram-split=low:0x0-0xc0000000 mmio-hole:0xc0000000-0x100000000 high:0x100000000-above\n\
start-info=0x6000 memmap=0x7000 modules=0x8000 cmdline=0x9000 cmdline-max=8191\n\
mptable=0xf0000 mptable-max=1024 lapic=0xfee00000 ioapic=0xfec00000\n\
low-reserved=0x0-0x5fff workspace=0xb000-0x9ffff legacy-hole=0xa0000-0xfffff\n\
loader-gap=0x100000-0xffffff kernel-min-paddr=0x1000000 physical-start=0x1000000\n\
initramfs=top-down-page-aligned modules-max=1\n\
base-cmdline=console=ttyS0 reboot=k panic=1 nomodule random.trust_cpu=off pci=off acpi=off cryptomgr.notests clocksource=kvm-clock\n";

/// The fixed-memory `x86_64` machine with up to 32 GiB RAM and sixteen processors.
pub const MACHINE_CONTRACT_V5: &[u8] = b"soma-x86_64-machine-contract-v5\n\
boot=pvh-direct elf=ET_EXEC note=XEN_ELFNOTE_PHYS32_ENTRY\n\
vcpu=1-16 ram-min=134217728 ram-max=34359738368 ram-step=4096\n\
ram-split=low:0x0-0xc0000000 mmio-hole:0xc0000000-0x100000000 high:0x100000000-above\n\
start-info=0x6000 memmap=0x7000 modules=0x8000 cmdline=0x9000 cmdline-max=8191\n\
mptable=0xf0000 mptable-max=1024 lapic=0xfee00000 ioapic=0xfec00000\n\
low-reserved=0x0-0x5fff workspace=0xb000-0x9ffff legacy-hole=0xa0000-0xfffff\n\
loader-gap=0x100000-0xffffff kernel-min-paddr=0x1000000 physical-start=0x1000000\n\
initramfs=top-down-page-aligned modules-max=1\n\
base-cmdline=console=ttyS0 reboot=k panic=1 nomodule random.trust_cpu=off pci=off acpi=off cryptomgr.notests clocksource=kvm-clock\n";

/// The machine contract with fixed guest cache geometry.
pub const MACHINE_CONTRACT_V6: &[u8] = b"soma-x86_64-machine-contract-v6\n\
boot=pvh-direct elf=ET_EXEC note=XEN_ELFNOTE_PHYS32_ENTRY\n\
vcpu=1-16 ram-min=134217728 ram-max=34359738368 ram-step=4096\n\
ram-split=low:0x0-0xc0000000 mmio-hole:0xc0000000-0x100000000 high:0x100000000-above\n\
start-info=0x6000 memmap=0x7000 modules=0x8000 cmdline=0x9000 cmdline-max=8191\n\
mptable=0xf0000 mptable-max=1024 lapic=0xfee00000 ioapic=0xfec00000\n\
low-reserved=0x0-0x5fff workspace=0xb000-0x9ffff legacy-hole=0xa0000-0xfffff\n\
loader-gap=0x100000-0xffffff kernel-min-paddr=0x1000000 physical-start=0x1000000\n\
cache=cpuid-4 line-bytes=64 ways=8 l1-sets=64 l2-sets=512 last-level-sets=4096\n\
initramfs=top-down-page-aligned modules-max=1\n\
base-cmdline=console=ttyS0 reboot=k panic=1 nomodule random.trust_cpu=off pci=off acpi=off cryptomgr.notests clocksource=kvm-clock\n";

/// The machine contract with high-throughput virtio-net offloads and 1024-entry rings.
pub const MACHINE_CONTRACT_V7: &[u8] = b"soma-x86_64-machine-contract-v7\n\
boot=pvh-direct elf=ET_EXEC note=XEN_ELFNOTE_PHYS32_ENTRY\n\
vcpu=1-16 ram-min=134217728 ram-max=34359738368 ram-step=4096\n\
ram-split=low:0x0-0xc0000000 mmio-hole:0xc0000000-0x100000000 high:0x100000000-above\n\
start-info=0x6000 memmap=0x7000 modules=0x8000 cmdline=0x9000 cmdline-max=8191\n\
mptable=0xf0000 mptable-max=1024 lapic=0xfee00000 ioapic=0xfec00000\n\
low-reserved=0x0-0x5fff workspace=0xb000-0x9ffff legacy-hole=0xa0000-0xfffff\n\
loader-gap=0x100000-0xffffff kernel-min-paddr=0x1000000 physical-start=0x1000000\n\
cache=cpuid-4 line-bytes=64 ways=8 l1-sets=64 l2-sets=512 last-level-sets=4096\n\
net=virtio-net-offloads csum=1 guest-csum=1 tso4=1 tso6=1 mrg-rxbuf=1 queues=receive:1024,transmit:1024\n\
initramfs=top-down-page-aligned modules-max=1\n\
base-cmdline=console=ttyS0 reboot=k panic=1 nomodule random.trust_cpu=off pci=off acpi=off cryptomgr.notests clocksource=kvm-clock\n";
