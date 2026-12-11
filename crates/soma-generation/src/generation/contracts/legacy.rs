//! Legacy `clocksource=kvm-clock` machine contracts for backwards-compatible Generation admission.
//!
//! Generations compiled while `clocksource=kvm-clock` was appended to `base-cmdline` carry the
//! exact `(command_line, machine_contract)` pair produced below. Admission accepts either the
//! current native-TSC pair or this exact legacy `kvm-clock` pair, strictly paired so mixed or
//! altered manifests still fail closed, while all newly compiled Generations omit
//! `clocksource=kvm-clock` so invariant-TSC hosts select `tsc`.

use soma_kvm::DeviceSet;

use super::{
    ContractBinding, MACHINE_CONTRACT_V1, MACHINE_CONTRACT_V2, MACHINE_CONTRACT_V3,
    MACHINE_CONTRACT_V4, MACHINE_CONTRACT_V5, MACHINE_CONTRACT_V6, MACHINE_CONTRACT_V7,
    kernel_command_line_for,
};

const BASE_ANCHOR: &str = "cryptomgr.notests";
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
        7 => Some(MACHINE_CONTRACT_V7),
        _ => None,
    }
}

/// Returns the legacy `clocksource=kvm-clock` machine contract binding for one version, or `None`
/// for a version this compiler does not build.
#[must_use]
pub(crate) fn legacy_machine_contract_for(version: u16) -> Option<ContractBinding> {
    let prefix = current_statement(version)?.strip_suffix(b"\n")?;
    let mut legacy = Vec::with_capacity(prefix.len() + KVM_CLOCK_LINE_SUFFIX.len());
    legacy.extend_from_slice(prefix);
    legacy.extend_from_slice(KVM_CLOCK_LINE_SUFFIX);
    Some(ContractBinding::of(version, &legacy))
}

/// Returns the legacy `clocksource=kvm-clock` kernel command line for one device set and contract
/// version, or `None` for an unknown version.
#[must_use]
pub(crate) fn legacy_kernel_command_line_for(devices: DeviceSet, version: u16) -> Option<Vec<u8>> {
    let current = String::from_utf8(kernel_command_line_for(devices, version)?).ok()?;
    let (head, tail) = current.split_once(BASE_ANCHOR)?;
    let mut legacy = String::with_capacity(current.len() + KVM_CLOCK_ARGUMENT.len());
    legacy.push_str(head);
    legacy.push_str(BASE_ANCHOR);
    legacy.push_str(KVM_CLOCK_ARGUMENT);
    legacy.push_str(tail);
    Some(legacy.into_bytes())
}
