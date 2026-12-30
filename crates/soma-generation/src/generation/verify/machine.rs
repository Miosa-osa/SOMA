//! Host-profile compatibility of one decoded manifest: contracts, shape, and Template groups.
//!
//! These are the security-critical fields the Host acts on when it builds a machine, so every
//! one is bounded, version-checked, and cross-checked against the fields it must agree with.

use soma::NetworkPolicy;
use soma_kvm::MachineContract;

use crate::generation::{
    contracts::{
        self, LAUNCH_PAGE_LAYOUT_VERSION, REPAIR_POLICY_VERSION, SNAPSHOT_CAPTURE_POINT_VERSION,
        SNAPSHOT_FORMAT_VERSION,
    },
    error::CompileError,
    manifest::{GenerationManifest, SnapshotBinding},
    request::{CompilerProfile, HOTPLUG_BLOCK_BYTES},
    template::{
        MAX_TTL_SECONDS, MAX_WORKLOAD_PROBE_BYTES, NetworkPolicyClass, network_policy_digest,
    },
};

use super::{
    Incompatibility,
    profile::{descriptor_nonzero, require},
};

const MIB: u64 = 1024 * 1024;
/// The machine contract's guest RAM floor and page granularity.
const MINIMUM_MEMORY_BYTES: u64 = 128 * MIB;
const MEMORY_PAGE_BYTES: u64 = 4096;

/// Rejects contract, shape, snapshot, repair, and Template fields that this host cannot honor.
///
/// # Errors
///
/// Returns one typed redacted rejection for the first violated invariant.
pub(crate) fn require_machine(
    manifest: &GenerationManifest,
    profile: &CompilerProfile,
) -> Result<(), CompileError> {
    require(
        manifest.extra_volume_slots <= crate::generation::manifest::MAX_EXTRA_VOLUME_SLOTS
            && (manifest.extra_volume_slots == 0
                || (manifest.compiler_policy_version >= 4 && manifest.persistence.enabled)),
        Incompatibility::ExtraVolumeSlots,
    )?;
    // The device set is derived from the manifest's own declared Template fields, so a manifest
    // whose command line or device contract belongs to a different machine than the one it
    // declares fails here rather than at the guest's first missing device.
    let devices = manifest.device_set();
    // The version the manifest declares selects both the command line and the binding it is
    // compared against, so an unknown version matches nothing and fails closed here rather than
    // being verified against some other contract's bytes.
    let version = manifest.machine_contract.version;
    let matches_current_cmdline = contracts::kernel_command_line_for(devices, version).as_deref()
        == Some(manifest.command_line.as_slice());
    let matches_legacy_cmdline = contracts::legacy_kernel_command_line_for(devices, version)
        .as_deref()
        == Some(manifest.command_line.as_slice());
    require(
        matches_current_cmdline || matches_legacy_cmdline,
        Incompatibility::CommandLine,
    )?;
    let expected_contract = if matches_current_cmdline {
        contracts::machine_contract_for(version)
    } else {
        contracts::legacy_machine_contract_for(version)
    };
    require(
        version == profile.machine_contract.version()
            && expected_contract == Some(manifest.machine_contract)
            && manifest.device_contract == contracts::device_contract_v1(devices)
            && manifest.cpu_template == contracts::cpu_template_v1(),
        Incompatibility::ContractStatement,
    )?;
    require_shape(manifest, profile.machine_contract)?;
    require_snapshot(manifest)?;
    require(
        manifest.repair.policy_version == REPAIR_POLICY_VERSION
            && manifest.repair.readiness_command_digest == contracts::readiness_command_digest(),
        Incompatibility::RepairPolicy,
    )?;
    require_template(manifest, profile)
}

fn require_shape(
    manifest: &GenerationManifest,
    contract: MachineContract,
) -> Result<(), CompileError> {
    let shape = manifest.shape;
    require(
        (MINIMUM_MEMORY_BYTES..=contract.max_memory_bytes()).contains(&shape.memory_bytes),
        Incompatibility::MemorySize,
    )?;
    require(
        shape.memory_bytes.is_multiple_of(MEMORY_PAGE_BYTES),
        Incompatibility::MemoryAlignment,
    )?;
    require_hotplug(manifest, contract)?;
    require(
        contract.accepts_vcpus(shape.vcpu_count),
        Incompatibility::VcpuCount,
    )?;
    require(
        shape.memory_slot_layout_version
            == contracts::memory_slot_layout_version(shape.memory_bytes),
        Incompatibility::MemorySlotVersion,
    )?;
    require(
        shape.launch_page_layout_version == LAUNCH_PAGE_LAYOUT_VERSION,
        Incompatibility::LaunchPageVersion,
    )
}

fn require_snapshot(manifest: &GenerationManifest) -> Result<(), CompileError> {
    let SnapshotBinding::Captured {
        format_version,
        memory,
        overlay,
        state,
        capture_point_version,
    } = manifest.snapshot
    else {
        return Ok(());
    };
    require(
        format_version == SNAPSHOT_FORMAT_VERSION
            && capture_point_version == SNAPSHOT_CAPTURE_POINT_VERSION,
        Incompatibility::SnapshotBinding,
    )?;
    descriptor_nonzero(&memory, Incompatibility::SnapshotBinding)?;
    descriptor_nonzero(&overlay, Incompatibility::SnapshotBinding)?;
    descriptor_nonzero(&state, Incompatibility::SnapshotBinding)
}

fn require_template(
    manifest: &GenerationManifest,
    profile: &CompilerProfile,
) -> Result<(), CompileError> {
    let template = &manifest.template;
    // No writable storage means no overlay device, so the manifest must name no template
    // either; any other size must name exactly one the compiler builds.
    let storage_declared = if template.writable_storage_bytes == 0 {
        manifest.overlay.templates.is_empty()
    } else {
        profile
            .overlay_capacities
            .contains(&template.writable_storage_bytes)
            && manifest
                .overlay
                .templates
                .iter()
                .any(|entry| entry.capacity == template.writable_storage_bytes)
    };
    require(storage_declared, Incompatibility::WritableStorage)?;
    require_network(manifest)?;
    require_probe(manifest)?;
    require(
        template.ttl_seconds > 0 && template.ttl_seconds <= MAX_TTL_SECONDS,
        Incompatibility::Ttl,
    )
}

/// Requires the declared class and the canonical policy digest to name the same policy.
fn require_network(manifest: &GenerationManifest) -> Result<(), CompileError> {
    let declared = manifest.template.network_policy_digest;
    let isolated = network_policy_digest(&NetworkPolicy::isolated())?;
    let runtime = network_policy_digest(&NetworkPolicy::runtime_default())?;
    let agrees = match manifest.template.network_policy_class {
        NetworkPolicyClass::Isolated => declared == isolated,
        NetworkPolicyClass::RuntimeDefault => declared == runtime,
        NetworkPolicyClass::Explicit => declared != isolated && declared != runtime,
    };
    require(agrees, Incompatibility::NetworkPolicy)
}

/// Requires an explicit workload probe to name one absolute executable without control bytes.
fn require_probe(manifest: &GenerationManifest) -> Result<(), CompileError> {
    let Some(probe) = manifest.template.workload_probe.as_deref() else {
        return Ok(());
    };
    require(
        !probe.is_empty()
            && probe.len() <= MAX_WORKLOAD_PROBE_BYTES
            && probe.starts_with(b"/")
            && !probe.iter().any(u8::is_ascii_control),
        Incompatibility::WorkloadProbe,
    )
}

/// The hotplug region the declared machine contract allows.
///
/// A machine without the memory device has none, so a non-zero region on a manifest that names
/// one is a machine the manifest describes wrongly. One with the device has a region that is
/// whole plug blocks, and the ceiling it reaches (boot plus region) is within the contract's.
fn require_hotplug(
    manifest: &GenerationManifest,
    contract: MachineContract,
) -> Result<(), CompileError> {
    let shape = manifest.shape;
    if !contract.has_memory_device() {
        return require(shape.hotplug_bytes == 0, Incompatibility::MemorySize);
    }
    require(
        shape.hotplug_bytes > 0
            && shape
                .memory_bytes
                .checked_add(shape.hotplug_bytes)
                .is_some_and(|ceiling| ceiling <= contract.max_memory_bytes()),
        Incompatibility::MemorySize,
    )?;
    require(
        shape.hotplug_bytes.is_multiple_of(HOTPLUG_BLOCK_BYTES),
        Incompatibility::MemoryAlignment,
    )
}
