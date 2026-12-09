//! Pre-`clocksource=kvm-clock` snapshot machine-contract digest for backwards-compatible restore.
//!
//! PR #288 appended `clocksource=kvm-clock` to the generated kernel command line hashed by
//! `machine_contract`. Snapshots captured immediately prior to #288 carry the digest of the
//! identical layout and command line without `clocksource=kvm-clock`. Restore accepts either the
//! current `kvm-clock` digest or this exact pre-`kvm-clock` digest, while all new captures still
//! bind the current `clocksource=kvm-clock` digest.

use crate::contract::MachineContract;
use crate::snapshot::{Digest, Hasher};
use crate::virtio::DeviceSet;
use crate::x86_64::{cmdline, launch_page, layout};

use super::contract_domain;

const KVM_CLOCK_ARGUMENT: &str = " clocksource=kvm-clock";

/// Digest of the pre-`clocksource=kvm-clock` machine contract for `contract` and `devices`.
#[must_use]
pub(super) fn legacy_machine_contract(
    contract: MachineContract,
    devices: DeviceSet,
) -> Option<Digest> {
    if matches!(contract, MachineContract::V7) {
        return None;
    }
    let current = cmdline::compose_generation_for(devices, contract);
    let (head, tail) = current.split_once(KVM_CLOCK_ARGUMENT)?;
    let mut legacy_cmdline = String::with_capacity(head.len() + tail.len());
    legacy_cmdline.push_str(head);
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
