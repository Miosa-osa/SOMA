//! The shape one cold boot starts from, and what a launch carries into it.
//!
//! Nothing here resolves a path: every file arrives as an open handle, because the jailed side
//! has an empty root, no procfs, and a filter that kills `open` once it narrows.

use soma_guest::{DeliveredHostLaunchMaterial, HostLaunchMaterial, LAUNCH_PAGE_SIZE, SecretFile};
use soma_kvm::x86_64::{DeviceIdentity, SandboxConfig, SandboxDisks};
use soma_kvm::{DeviceSet, MachineContract};

use super::super::identity::{GUEST_MAC, now_unix_nanos};

/// What one Instance's launch carries into the machine that will serve it.
///
/// The two travel together because they are consumed together and in one order: the material
/// authenticates the session, and the secrets are the first thing placed over it.
pub struct LaunchInputs<'a> {
    pub material: HostLaunchMaterial,
    pub secrets: &'a [SecretFile],
    /// Whether a Suspend may be acknowledged: only a machine whose owner reads it into a
    /// Suspension afterwards (ADR 0034). Every other one refuses with nothing sent.
    pub suspendable: bool,
}

/// Writes the launch page with the time it is written at.
///
/// The guest sets its clock to that time. The network's own sample is from when it was assigned,
/// and copying a volume and restoring a machine since then left the guest that far behind.
///
/// # Errors
///
/// Returns the error of `write`.
pub(super) fn deliver<E>(
    material: HostLaunchMaterial,
    write: impl FnOnce(&[u8; LAUNCH_PAGE_SIZE]) -> Result<(), E>,
) -> Result<DeliveredHostLaunchMaterial, E> {
    material
        .with_time_sample(now_unix_nanos())
        .deliver_with(write)
}

/// The opened artifacts and declared shape one cold boot starts from.
pub struct ColdBootInputs {
    pub kernel: std::fs::File,
    pub initramfs: std::fs::File,
    pub root: std::fs::File,
    /// The Instance-private head, or `None` for a Generation with no writable storage.
    pub overlay: Option<std::fs::File>,
    /// The Instance's durable volume file, or `None` for a Generation that declares none.
    ///
    /// A cold boot writes it from the first instruction, so it is the file rather than a
    /// placeholder: there is no swap to wait for.
    pub volume: Option<std::fs::File>,
    pub ram_bytes: u64,
    pub guest_cid: u32,
    /// The vCPU count the Generation declared; one thread runs each.
    pub vcpus: u16,
    /// The machine contract the Generation was built under.
    pub contract: MachineContract,
    pub devices: DeviceSet,
    /// The resizable region the Generation declared, placed above the machine's RAM.
    pub hotplug: Option<soma_kvm::memory_layout::HotplugRegion>,
    /// Opt-in writeback mode for the ephemeral private overlay disk only.
    pub ephemeral_writeback: bool,
    /// Opt-in transparent hugepages (`MADV_HUGEPAGE`) for guest RAM and hotplug memory.
    pub huge_pages: bool,
}

/// The device identity and shape one sandbox is given.
#[must_use]
pub fn config(inputs: ColdBootInputs) -> SandboxConfig {
    let ColdBootInputs {
        kernel,
        initramfs,
        root,
        overlay,
        volume,
        ram_bytes,
        guest_cid,
        vcpus,
        contract,
        devices,
        hotplug,
        ephemeral_writeback,
        huge_pages,
    } = inputs;
    SandboxConfig {
        kernel,
        initramfs,
        disks: SandboxDisks {
            root,
            overlay,
            volume,
            // A worker is handed the Instance's own volume, never a capture's placeholder.
            volume_placeholder: false,
        },
        identity: DeviceIdentity {
            guest_cid,
            guest_mac: GUEST_MAC,
        },
        ram_bytes,
        vcpus,
        contract,
        devices,
        hotplug,
        ephemeral_writeback,
        huge_pages,
    }
}

#[cfg(test)]
mod tests {
    use soma_guest::{GuestLaunchMaterial, HostLaunchMaterial};

    use super::super::super::identity::{link_down_network, now_unix_nanos};
    use super::deliver;

    #[test]
    fn a_guest_is_given_the_time_its_page_was_written_and_not_the_time_of_its_network() {
        let network = link_down_network(7).expect("network");
        let material =
            HostLaunchMaterial::generate([1; 32], [2; 16], [3; 16], network).expect("material");
        // The restore that runs between the two.
        std::thread::sleep(std::time::Duration::from_millis(20));

        let restored = now_unix_nanos();
        let mut page = None;
        deliver(material, |written| {
            page = Some(*written);
            Ok::<(), ()>(())
        })
        .expect("delivered");

        let guest = GuestLaunchMaterial::take_from_page(&mut page.expect("page")).expect("guest");
        let given = guest.network();
        assert!(given.time_sample_nanos() >= restored);
        assert_eq!(given.address(), network.address());
    }
}
