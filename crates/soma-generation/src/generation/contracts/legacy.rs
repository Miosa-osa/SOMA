//! Pre-`clocksource=kvm-clock` machine contracts for backwards-compatible Generation admission.
//!
//! PR #288 appended `clocksource=kvm-clock` to the base kernel command line and canonical
//! machine-contract statements for versions 1 through 6. Admission accepts either the current
//! `kvm-clock` `(command_line, machine_contract)` pair or this exact pre-`kvm-clock` pair;
//! strictly paired so mixed or altered manifests still fail closed, while all newly compiled
//! Generations continue to emit `clocksource=kvm-clock`.

use soma_kvm::DeviceSet;

use super::{
    ContractBinding, MACHINE_CONTRACT_V1, MACHINE_CONTRACT_V2, MACHINE_CONTRACT_V3,
    MACHINE_CONTRACT_V4, MACHINE_CONTRACT_V5, MACHINE_CONTRACT_V6, kernel_command_line_for,
};

const KVM_CLOCK_ARGUMENT: &str = " clocksource=kvm-clock";
const KVM_CLOCK_LINE_SUFFIX: &[u8] = b" clocksource=kvm-clock\n";

fn current_statement(version: u16) -> Option<&'static [u8]> {
    match version {
        1 => Some(MACHINE_CONTRACT_V1),
        2 => Some(MACHINE_CONTRACT_V2),
        3 => Some(MACHINE_CONTRACT_V3),
        4 => Some(MACHINE_CONTRACT_V4),
        5 => Some(MACHINE_CONTRACT_V5),
        6 => Some(MACHINE_CONTRACT_V6),
        _ => None,
    }
}

/// Returns the pre-`clocksource=kvm-clock` machine contract binding for one version, or `None`
/// for a version this compiler does not build.
#[must_use]
pub(crate) fn legacy_machine_contract_for(version: u16) -> Option<ContractBinding> {
    let prefix = current_statement(version)?.strip_suffix(KVM_CLOCK_LINE_SUFFIX)?;
    let mut legacy = Vec::with_capacity(prefix.len() + 1);
    legacy.extend_from_slice(prefix);
    legacy.push(b'\n');
    Some(ContractBinding::of(version, &legacy))
}

/// Returns the pre-`clocksource=kvm-clock` kernel command line for one device set and contract
/// version, or `None` for an unknown version.
#[must_use]
pub(crate) fn legacy_kernel_command_line_for(devices: DeviceSet, version: u16) -> Option<Vec<u8>> {
    let current = String::from_utf8(kernel_command_line_for(devices, version)?).ok()?;
    let (head, tail) = current.split_once(KVM_CLOCK_ARGUMENT)?;
    let mut legacy = String::with_capacity(head.len() + tail.len());
    legacy.push_str(head);
    legacy.push_str(tail);
    Some(legacy.into_bytes())
}
