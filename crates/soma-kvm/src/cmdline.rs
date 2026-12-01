//! The single place that composes the SOMA-owned kernel command line.
//!
//! The fixed ordered set comes from the machine contract. SOMA appends only the arguments its
//! own initramfs and challenge need, so the complete line stays a function of the contract and
//! the boot inputs and can become part of `GenerationId` later. Callers never inject text.

use std::fmt::Write as _;

use crate::contract::MachineContract;
use crate::virtio::DeviceSet;

/// The fixed ordered diagnostic arguments of machine contract version 1.
///
/// They are the version 1 list restated here so the diagnostic boot keeps the spelling it has
/// always had; the contract module owns the list a Generation is composed from.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) const FIXED_ARGUMENTS: [&str; 10] = crate::contract::V1_BASE_ARGUMENTS;

/// Init path inside the SOMA initramfs fixture and the compiled Generation initramfs.
pub(crate) const INITRAMFS_INIT: &str = "rdinit=/init";
/// The immutable root, which every Generation has.
pub(crate) const GENERATION_LOWER: &str = "soma.lower=/dev/vda";
/// The private overlay head, named only by a Generation that declared writable storage.
pub(crate) const GENERATION_UPPER: &str = "soma.upper=/dev/vdb";
/// The network interface, named only by a Generation that declared a network device.
pub(crate) const GENERATION_NET: &str = "soma.net=eth0";
/// The declaration naming the durable data volume, for a Generation that carries one.
pub(crate) const GENERATION_VOLUME: &str = "soma.volume=/dev/vdc";
/// The kernel argument that carries the challenge nonce to the guest.
///
/// Gated with the machine tree that composes diagnostic boots: on client
/// targets no diagnostic boot exists, only Generation-line composition.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) const NONCE_ARGUMENT: &str = "soma.nonce";
/// The prefix of the challenge-bound sentinel the guest writes to its console.
pub(crate) const SENTINEL_PREFIX: &str = "SOMA-BOOT-";

/// A fresh 64-bit challenge that binds one boot's serial sentinel to one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BootNonce([u8; 8]);

impl BootNonce {
    /// Wraps caller-supplied fresh bytes.
    #[must_use]
    pub const fn new(bytes: [u8; 8]) -> Self {
        Self(bytes)
    }

    /// Lowercase hexadecimal encoding, sixteen characters.
    #[must_use]
    pub fn hex(&self) -> String {
        self.0
            .iter()
            .fold(String::with_capacity(16), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            })
    }

    /// The exact line the guest must write, without its trailing newline.
    #[must_use]
    pub fn sentinel(&self) -> String {
        format!("{SENTINEL_PREFIX}{}", self.hex())
    }
}

/// Composes the complete command line for one compiled Generation: the fixed contract set, the
/// `virtio_mmio.device=` declarations for the devices this Generation has, the initramfs init,
/// and the identification of each of those devices the guest agent has to find.
///
/// The command line is what tells the guest which devices exist, so the same [`DeviceSet`]
/// decides both which devices are built and which the guest is told to look for. A guest whose
/// line names no upper mounts its root read-only; one whose line names no interface performs no
/// network repair. It must equal the command line bound into the Generation manifest byte for
/// byte, which is what makes a device-set mismatch a refused restore rather than a guest that
/// waits forever for a device nobody built.
#[must_use]
pub fn compose_generation(devices: DeviceSet) -> String {
    compose_generation_for(devices, MachineContract::V1)
}

/// Composes the complete command line for one compiled Generation under `contract`.
///
/// Version 1 and version 2 differ only in the fixed ordered set the contract owns, so the
/// device declarations, the init, and the disk and network names are composed identically and
/// a Generation's line stays a function of its contract and its device set alone.
#[must_use]
pub fn compose_generation_for(devices: DeviceSet, contract: MachineContract) -> String {
    let mut arguments = vec![
        contract.base_arguments().join(" "),
        crate::virtio::kernel_command_line(devices),
        INITRAMFS_INIT.to_owned(),
        GENERATION_LOWER.to_owned(),
    ];
    if devices.overlay() {
        arguments.push(GENERATION_UPPER.to_owned());
    }
    if devices.net() {
        arguments.push(GENERATION_NET.to_owned());
    }
    if devices.volume() {
        arguments.push(GENERATION_VOLUME.to_owned());
    }
    arguments.join(" ")
}

/// Composes the complete command line for one diagnostic boot.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) fn compose(initramfs: bool, nonce: Option<&BootNonce>) -> String {
    let mut arguments: Vec<String> = FIXED_ARGUMENTS.iter().map(|s| (*s).to_owned()).collect();
    if initramfs {
        arguments.push(INITRAMFS_INIT.to_owned());
    }
    if let Some(nonce) = nonce {
        arguments.push(format!("{NONCE_ARGUMENT}={}", nonce.hex()));
    }
    arguments.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    // The contract constant lives inside the x86_64 machine tree; the
    // composition itself is portable, so only the comparisons against that
    // constant are gated, not this module.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    use crate::x86_64::boot_info::DIAGNOSTIC_CMDLINE;

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn fixed_set_matches_the_contract_line() {
        assert_eq!(compose(false, None), DIAGNOSTIC_CMDLINE);
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn generation_line_is_contract_devices_init_and_disks() {
        let line = compose_generation(DeviceSet::FULL);
        assert!(line.starts_with(DIAGNOSTIC_CMDLINE));
        assert!(line.contains(" virtio_mmio.device=4K@0xd0000000:5:0 "));
        assert!(line.contains(" virtio_mmio.device=4K@0xd0004000:9:4 "));
        assert!(
            line.ends_with(" rdinit=/init soma.lower=/dev/vda soma.upper=/dev/vdb soma.net=eth0")
        );
        assert_eq!(line.matches("virtio_mmio.device=").count(), 5);
        assert!(!line.contains("soma.nonce"));
    }

    #[test]
    fn version_two_line_drops_only_noapic_from_the_version_one_line() {
        let v1 = compose_generation(DeviceSet::FULL);
        let v2 = compose_generation_for(DeviceSet::FULL, MachineContract::V2);
        assert!(v1.contains(" noapic "));
        assert!(!v2.contains("noapic"));
        assert_eq!(v1.replace(" noapic", ""), v2);
        assert_eq!(
            v2.matches("virtio_mmio.device=").count(),
            v1.matches("virtio_mmio.device=").count()
        );
    }

    #[test]
    fn a_read_only_generation_declares_neither_the_overlay_page_nor_an_upper() {
        let line = compose_generation(DeviceSet::new(false, false));
        assert_eq!(line.matches("virtio_mmio.device=").count(), 3);
        assert!(!line.contains("0xd0001000"));
        assert!(!line.contains("0xd0002000"));
        // The slots that remain keep the addresses they always had, so the guest's root device
        // is still the first block device and no address depends on what was left out.
        assert!(line.contains(" virtio_mmio.device=4K@0xd0000000:5:0 "));
        assert!(line.contains(" virtio_mmio.device=4K@0xd0003000:8:3 "));
        assert!(line.ends_with(" rdinit=/init soma.lower=/dev/vda"));
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn appends_init_and_nonce_in_a_fixed_order() {
        let nonce = BootNonce::new([0xde, 0xad, 0xbe, 0xef, 0x00, 0x11, 0x22, 0x33]);
        assert_eq!(nonce.hex(), "deadbeef00112233");
        assert_eq!(nonce.sentinel(), "SOMA-BOOT-deadbeef00112233");
        assert_eq!(
            compose(true, Some(&nonce)),
            format!("{DIAGNOSTIC_CMDLINE} rdinit=/init soma.nonce=deadbeef00112233")
        );
        assert_eq!(
            compose(true, None),
            format!("{DIAGNOSTIC_CMDLINE} rdinit=/init")
        );
    }
}
