//! Has the source machine booted and captured at the guest agent's repair point.
//!
//! The source machine is booted with **no launch page**, so it reaches the repair point with no
//! Instance identity, no session, and no key anywhere in guest memory. That is what makes the
//! captured object safe to share across every Instance restored from it.

use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    num::NonZeroU64,
    path::Path,
};

use soma_generation::{
    ArtifactDescriptor, ArtifactRole, CandidateId, GenerationManifest, PublishedCandidate,
    Sha256Digest, generation_manifest::decode_candidate, open_artifact,
};
use soma_local::CapturedIn;
use soma_vmm::{
    ContractVersion, DeclaredDevices, DiskBytes, Generation, GenerationId, HotplugBytes,
    MachineSpec, MemoryBytes, VcpuCount, sandbox::SourceDisks,
};

use super::MIB;
use super::publish::{Staged, candidate_bytes, install_and_publish, source_head};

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
    manifest: &GenerationManifest,
    entry: &Path,
) -> Result<Option<File>, Box<dyn Error>> {
    let bytes = volume_bytes(manifest);
    if bytes == 0 {
        return Ok(None);
    }
    let path = entry.join("capture-volume.img");
    let file = File::create(&path)?;
    file.set_len(bytes)?;
    Ok(Some(file))
}

/// The size of the volume the Generation declares, or zero for one without.
fn volume_bytes(manifest: &GenerationManifest) -> u64 {
    if manifest.persistence.enabled {
        u64::from(manifest.persistence.size_class_gib) * 1024 * MIB
    } else {
        0
    }
}

/// The machine the Candidate declares, which is the one the source machine is built as.
///
/// A resizable memory region is declared exactly when the device for it is; one without the other
/// is refused before anything is booted rather than resolved by preferring one.
fn declared_generation(
    manifest: &GenerationManifest,
    candidate_id: [u8; 32],
    ram_bytes: u64,
    disk_bytes: u64,
) -> Result<Generation, Box<dyn Error>> {
    let declared = manifest.device_set();
    let hotplug_bytes = manifest.shape.hotplug_bytes;
    if declared.mem() != (hotplug_bytes > 0) {
        return Err("the Candidate's device set and its declared hotplug size disagree".into());
    }
    let mut machine = MachineSpec::new(
        VcpuCount::new(manifest.shape.vcpu_count)?,
        MemoryBytes::new(ram_bytes)?,
        DiskBytes::new(disk_bytes)?,
    )
    .with_contract(ContractVersion::new(manifest.machine_contract.version)?);
    if declared.mem() {
        machine = machine.with_hotplug(HotplugBytes::new(hotplug_bytes)?);
    }
    let mut devices = DeclaredDevices::new(declared.overlay(), declared.net())
        .with_extra_volumes(declared.extra_volumes());
    if let Some(capacity) = NonZeroU64::new(volume_bytes(manifest)) {
        devices = devices.with_volume_capacity(capacity);
    }
    Ok(Generation::new(
        GenerationId::new(candidate_id)?,
        machine,
        devices,
    ))
}

pub(super) fn run(entry: &Path, memory_mib: u64) -> Result<(), Box<dyn Error>> {
    let place = soma_local::capture_place()?;
    if place == CapturedIn::ThisProcess {
        eprintln!("capture_snapshot: the source machine runs without a jail");
    }
    let store = entry.join("store");
    let bytes = fs::read(entry.join("candidate.somacan"))?;
    let candidate = published_candidate(&bytes)?;
    let manifest = &candidate.manifest;
    let open = |what: &str, descriptor: &ArtifactDescriptor| {
        open_artifact(&store, descriptor).map_err(|error| format!("{what}: {error:?}"))
    };
    let template = manifest
        .overlay
        .templates
        .first()
        .filter(|_| manifest.device_set().overlay())
        .ok_or("a Generation without a writable disk cannot be captured")?;

    let snapshot = entry.join("snapshot");
    if snapshot.exists() {
        return Err(format!(
            "{} already exists; remove it to recapture",
            snapshot.display()
        )
        .into());
    }
    fs::create_dir_all(&snapshot)?;
    // The agent warms the workload runtime itself before it parks, so the runtime's pages are
    // resident when the capture records guest memory. Nothing is seeded into the overlay here:
    // the agent requires a sterile upper layer and refuses to boot if anything is placed in it.
    let head_path = entry.join("capture-head.ext4");
    let head = source_head(
        &mut open("overlay template", &template.descriptor)?,
        &head_path,
    )?;
    let ram_bytes = memory_mib * MIB;
    let generation = declared_generation(
        manifest,
        candidate_bytes(candidate.id.as_str())?,
        ram_bytes,
        head.metadata()?.len(),
    )?;
    let mut written = Staged::create(&snapshot, ram_bytes, head.metadata()?.len())?;
    let console_path = entry.join("capture-console.log");
    let console = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&console_path)?;
    let disks = SourceDisks {
        kernel: open("kernel", &manifest.kernel.descriptor)?,
        initramfs: open("initramfs", &manifest.initramfs.descriptor)?,
        root: open("root", &manifest.root.descriptor)?,
        overlay: Some(head),
        volume: declared_volume(manifest, entry)?,
    };
    let captured = soma_local::capture_source(place, &generation, disks, written.outputs(console)?);
    let _ignored = fs::remove_file(&head_path);
    captured.map_err(|error| failed(&error, &console_path))?;
    written.publish(&snapshot)?;
    install_and_publish(entry, &store, &candidate, &mut written)
}

/// The reason with the end of the guest's console, which is where a guest says why it stopped.
fn failed(reason: &str, console: &Path) -> String {
    let console = fs::read(console).unwrap_or_default();
    let console = String::from_utf8_lossy(&console);
    let mut tail: Vec<&str> = console.lines().rev().take(12).collect();
    tail.reverse();
    if tail.is_empty() {
        format!("capture failed: {reason}")
    } else {
        format!(
            "capture failed: {reason}\nconsole tail:\n  {}",
            tail.join("\n  ")
        )
    }
}
