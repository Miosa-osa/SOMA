//! Boots the source machine and captures it at the guest agent's repair point.
//!
//! The source machine is booted with **no launch page**, so it reaches the repair point with no
//! Instance identity, no session, and no key anywhere in guest memory. That is what makes the
//! captured object safe to share across every Instance restored from it.

use std::{
    error::Error,
    fs::{self, File},
    path::Path,
    time::{Duration, Instant},
};

use soma_generation::{
    ArtifactDescriptor, ArtifactRole, CandidateId, PublishedCandidate, Sha256Digest,
    generation_manifest::decode_candidate, open_artifact,
};
use soma_kvm::x86_64::{
    CaptureRequest, DeviceIdentity, SandboxConfig, SandboxDisks, SandboxMachine, capture,
};

use super::publish::{candidate_bytes, install_and_publish, source_head};
use super::{CAPTURE_CID, GUEST_MAC, MIB, PAUSE_GRACE, REPAIR_POINT_DEADLINE, REPAIR_POINT_LINE};

/// The Candidate the entry's own bytes publish.
fn published_candidate(bytes: &[u8]) -> Result<PublishedCandidate, Box<dyn Error>> {
    let candidate = PublishedCandidate {
        id: CandidateId::of(bytes),
        descriptor: ArtifactDescriptor {
            role: ArtifactRole::GenerationCandidate,
            digest: Sha256Digest::of(bytes),
            size: u64::try_from(bytes.len())?,
        },
        manifest: decode_candidate(bytes).map_err(|error| format!("{error:?}"))?,
    };
    Ok(candidate)
}

/// The sparse placeholder a persistent Generation is captured with, or none for one without.
///
/// The file's length is the class the manifest fixes, because that length is the capacity the
/// device is declared with and therefore what the captured device state records. Nothing is
/// written into it: the captured machine mounts it as an empty ext4 filesystem at most, and a
/// launch binds the Instance's own file over it before the guest ever runs.
fn declared_volume(
    manifest: &soma_generation::GenerationManifest,
    entry: &Path,
) -> Result<Option<File>, Box<dyn Error>> {
    if !manifest.persistence.enabled {
        return Ok(None);
    }
    let path = entry.join("capture-volume.img");
    let bytes = u64::from(manifest.persistence.size_class_gib) * GIB;
    let file = File::create(&path)?;
    file.set_len(bytes)?;
    Ok(Some(file))
}

/// Bytes in one gibibyte.
const GIB: u64 = 1024 * MIB;

/// The machine contract the Candidate declares, resolved or refused.
///
/// The source machine is built as exactly the machine the Candidate names: a multi-vCPU
/// Generation is captured on a multi-vCPU machine, and a version 2 snapshot describes a version 2
/// machine. A contract this host cannot build is refused before anything is booted.
fn declared_contract(
    manifest: &soma_generation::GenerationManifest,
) -> Result<soma_kvm::MachineContract, Box<dyn Error>> {
    soma_kvm::MachineContract::require(manifest.machine_contract.version).map_err(|error| {
        format!("the Candidate names a machine contract this host cannot build: {error:?}").into()
    })
}

/// The resizable memory region the Candidate declared, placed above the capture machine's RAM.
///
/// The source machine is built with the memory device exactly when the Generation declares one
/// (a version 3 manifest binds its size in the shape), at the address every boot path and the
/// prepared pool place it from the size alone. A device without a size, or a size without the
/// device, is refused before anything is booted rather than resolved by preferring one.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn declared_hotplug(
    devices: soma_kvm::DeviceSet,
    ram_bytes: u64,
    hotplug_bytes: u64,
) -> Result<Option<soma_kvm::memory_layout::HotplugRegion>, Box<dyn Error>> {
    use soma_kvm::memory_layout::{GuestLayout, HotplugRegion};
    match (devices.mem(), hotplug_bytes) {
        (false, 0) => Ok(None),
        (true, bytes) if bytes > 0 => {
            let layout = GuestLayout::new(ram_bytes)
                .map_err(|error| format!("capture memory layout: {error:?}"))?;
            HotplugRegion::new(layout, bytes)
                .map(Some)
                .map_err(|error| format!("declared hotplug region: {error:?}").into())
        }
        _ => Err("the Candidate's device set and its declared hotplug size disagree".into()),
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[allow(
    clippy::too_many_lines,
    reason = "sequential capture setup and verification steps"
)]
pub(super) fn run(entry: &Path, memory_mib: u64) -> Result<(), Box<dyn Error>> {
    let store = entry.join("store");
    let bytes = fs::read(entry.join("candidate.somacan"))?;
    let candidate = published_candidate(&bytes)?;
    let manifest = candidate.manifest.clone();
    let candidate_id = candidate_bytes(candidate.id.as_str())?;

    let kernel = open_artifact(&store, &manifest.kernel.descriptor)
        .map_err(|error| format!("kernel: {error:?}"))?;
    let initramfs = open_artifact(&store, &manifest.initramfs.descriptor)
        .map_err(|error| format!("initramfs: {error:?}"))?;
    let mut root = open_artifact(&store, &manifest.root.descriptor)
        .map_err(|error| format!("root: {error:?}"))?;
    // The source machine is built as exactly the machine the Candidate declares. A Candidate
    // with no writable storage has no template to open, no head to seed, and publishes no
    // `overlay.raw`, so every Instance restored from its snapshot clones nothing.
    let devices = manifest.device_set();
    let mut template = if devices.overlay() {
        let template_descriptor = &manifest
            .overlay
            .templates
            .first()
            .ok_or("the Candidate declares writable storage but no overlay template")?
            .descriptor;
        Some(
            open_artifact(&store, template_descriptor)
                .map_err(|error| format!("overlay template: {error:?}"))?,
        )
    } else {
        None
    };

    let snapshot = entry.join("snapshot");
    if snapshot.exists() {
        return Err(format!(
            "{} already exists; remove it to recapture",
            snapshot.display()
        )
        .into());
    }
    // The capture writes staging objects inside this directory; it does not create it.
    fs::create_dir_all(&snapshot)?;
    let head_path = entry.join("capture-head.ext4");
    let mut head = template
        .as_mut()
        .map(|template| source_head(template, &head_path))
        .transpose()?;
    // The agent warms the workload runtime itself before it parks, so the runtime's pages are
    // resident when the capture records guest memory. Nothing is seeded into the overlay here:
    // the agent requires a sterile upper layer and refuses to boot if anything is placed in it.

    let contract = declared_contract(&manifest)?;
    let hotplug = declared_hotplug(devices, memory_mib * MIB, manifest.shape.hotplug_bytes)?;
    // A Generation that declares a durable volume is captured with the device it declares: the
    // machine gets a sparse file of the class the manifest fixes, so the captured device state
    // carries the capacity every launch and restore of this Generation will agree with. The file
    // is scratch inside this capture's own directory and never a tenant's data.
    let volume = declared_volume(&manifest, entry)?;
    let config = SandboxConfig {
        kernel,
        initramfs,
        disks: SandboxDisks {
            root: open_artifact(&store, &manifest.root.descriptor)
                .map_err(|error| format!("root: {error:?}"))?,
            overlay: head.as_ref().map(File::try_clone).transpose()?,
            volume: volume.as_ref().map(File::try_clone).transpose()?,
            volume_placeholder: true,
        },
        identity: DeviceIdentity {
            guest_cid: CAPTURE_CID,
            guest_mac: GUEST_MAC,
        },
        ram_bytes: memory_mib * MIB,
        vcpus: manifest.shape.vcpu_count,
        contract,
        devices,
        hotplug,
        ephemeral_writeback: false,
        huge_pages: false,
    };

    let mut sandbox = SandboxMachine::create(config).map_err(|error| format!("create: {error}"))?;
    sandbox.watch_console(REPAIR_POINT_LINE);
    // Deliberately no launch page: the source must reach its repair point carrying no Instance
    // identity, no session, and no key, because every restore shares these captured bytes.
    sandbox.start().map_err(|error| format!("start: {error}"))?;

    let started = Instant::now();
    let outcome = capture(
        &mut sandbox,
        CaptureRequest {
            paths: soma_kvm::x86_64::SnapshotPaths::new(snapshot.clone()),
            candidate_id,
            root: &mut root,
            overlay: head.as_mut(),
            repair_point_line: REPAIR_POINT_LINE.to_vec(),
            point: soma_kvm::x86_64::CapturePoint::ConsoleLine,
            grace: PAUSE_GRACE,
            contract,
        },
        started + REPAIR_POINT_DEADLINE,
    );
    let evidence = sandbox.finish(Duration::from_secs(10));
    let _ignored = fs::remove_file(&head_path);

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let console = String::from_utf8_lossy(&evidence.serial);
            let tail: Vec<&str> = console.lines().rev().take(12).collect();
            return Err(format!(
                "capture failed: {error:?}\nconsole tail:\n  {}",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n  ")
            )
            .into());
        }
    };

    // The transcript up to the repair point is the evidence of what ran before the capture,
    // such as a declared capture warm plan, so it is kept rather than discarded on success.
    fs::write(
        entry.join("capture-console.log"),
        String::from_utf8_lossy(&evidence.serial).as_bytes(),
    )?;
    install_and_publish(entry, &store, &candidate, &outcome)
}
