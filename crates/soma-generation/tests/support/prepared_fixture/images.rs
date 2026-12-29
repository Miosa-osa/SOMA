#![allow(dead_code)]

use std::{
    fs::{self, File},
    io::{Seek as _, SeekFrom, Write as _},
    path::Path,
};

use sha2::{Digest as _, Sha256};
use soma_generation::{
    ArtifactDescriptor, ArtifactRole, Sha256Digest, erofs,
    overlay::{OVERLAY_VOLUME_LABEL, derive_overlay_hash_seed, derive_overlay_uuid},
};
use soma_kvm::snapshot::{
    Digest as SnapDigest,
    device_state::{
        BlockState, DeviceKind, DeviceSpecific, DeviceState, QueueState, TransportState,
    },
    manifest::{
        Architecture, CandidateId as SnapCandidateId, HostCapability, HostRequirements,
        Manifest as SnapManifest, ManifestHeader, PageSize,
    },
    memory::MemoryDescriptor,
    section::{Section, SectionRole},
};

/// Canonical `SOMARFS` v1 manifest containing only the root directory (`""`, mode `0755`).
pub fn minimal_root_tree_manifest() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"SOMARFS\0");
    out.extend_from_slice(&1_u16.to_be_bytes());
    out.extend_from_slice(&1_u16.to_be_bytes());
    out.extend_from_slice(&1_u32.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.push(1);
    out.extend_from_slice(&0o755_u32.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&0_u64.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out
}

/// Minimal valid 8 KiB uncompressed EROFS image matching `minimal_root_tree_manifest`.
pub fn minimal_erofs_image(uuid: [u8; 16], epoch: u64) -> Vec<u8> {
    let mut img = vec![0_u8; 8192];
    let sb = &mut img[1024..1152];
    sb[0..4].copy_from_slice(&0xE0F5_E1E2_u32.to_le_bytes());
    sb[12] = 12;
    sb[14..16].copy_from_slice(&0_u16.to_le_bytes());
    sb[16..24].copy_from_slice(&1_u64.to_le_bytes());
    sb[24..32].copy_from_slice(&epoch.to_le_bytes());
    sb[40..44].copy_from_slice(&1_u32.to_le_bytes());
    sb[48..64].copy_from_slice(&uuid);
    sb[64..64 + erofs::EROFS_VOLUME_LABEL.len()]
        .copy_from_slice(erofs::EROFS_VOLUME_LABEL.as_bytes());
    let inode = &mut img[4096..4128];
    inode[4..6].copy_from_slice(&(0o040_000_u16 | 0o755).to_le_bytes());
    inode[6..8].copy_from_slice(&2_u16.to_le_bytes());
    img
}

/// Writes a sparse ext4 template blob with a verified superblock and returns its descriptor.
pub fn write_sparse_ext4_blob(
    blobs: &Path,
    capacity: u64,
    log_block_size: u32,
) -> ArtifactDescriptor {
    let mut sb = [0_u8; 1024];
    let blocks = capacity / 4096;
    sb[0x04..0x08].copy_from_slice(
        &u32::try_from(blocks & 0xffff_ffff)
            .expect("lo")
            .to_le_bytes(),
    );
    sb[0x150..0x154].copy_from_slice(&u32::try_from(blocks >> 32).expect("hi").to_le_bytes());
    sb[0x18..0x1c].copy_from_slice(&log_block_size.to_le_bytes());
    sb[0x38..0x3a].copy_from_slice(&0xEF53_u16.to_le_bytes());
    sb[0x58..0x5a].copy_from_slice(&256_u16.to_le_bytes());
    sb[0x68..0x78].copy_from_slice(&derive_overlay_uuid(capacity));
    sb[0x78..0x78 + OVERLAY_VOLUME_LABEL.len()].copy_from_slice(OVERLAY_VOLUME_LABEL.as_bytes());
    sb[0xec..0xfc].copy_from_slice(&derive_overlay_hash_seed(capacity));

    let mut hasher = Sha256::new();
    let zeros = vec![0_u8; 64 * 1024];
    hasher.update(&zeros[..1024]);
    hasher.update(sb);
    let mut remaining = capacity - 2048;
    while remaining > 0 {
        let chunk = usize::try_from(remaining.min(zeros.len() as u64)).expect("chunk");
        hasher.update(&zeros[..chunk]);
        remaining -= chunk as u64;
    }
    let mut digest_bytes = [0_u8; 32];
    digest_bytes.copy_from_slice(hasher.finalize().as_ref());
    let digest = Sha256Digest::from_bytes(digest_bytes);
    let hex = digest.to_string();
    let hex = hex.strip_prefix("sha256:").expect("hex");
    let path = blobs.join(hex);
    let mut file = File::create(&path).expect("create overlay blob");
    file.set_len(capacity).expect("set sparse length");
    file.seek(SeekFrom::Start(1024)).expect("seek superblock");
    file.write_all(&sb).expect("write ext4 superblock");
    file.sync_all().expect("sync overlay blob");
    ArtifactDescriptor {
        role: ArtifactRole::OverlayTemplate,
        digest,
        size: capacity,
    }
}

pub fn build_snapshot_state(
    candidate: Sha256Digest,
    memory: ArtifactDescriptor,
    overlay: ArtifactDescriptor,
) -> Vec<u8> {
    let header = ManifestHeader {
        architecture: Architecture::X86_64,
        page_size: PageSize::FOUR_KIB,
        candidate_id: SnapCandidateId::new(*candidate.as_bytes()).expect("candidate id"),
        machine_contract: SnapDigest::of(b"mc"),
        device_contract: SnapDigest::of(b"dc"),
        cpu_template: SnapDigest::of(b"cpu"),
        host: HostRequirements::new(12, vec![HostCapability::UserMemory], 1).expect("host req"),
        memory: MemoryDescriptor::new(
            SnapDigest::from_bytes(*memory.digest.as_bytes()),
            memory.size,
            4096,
        )
        .expect("mem desc"),
        vcpu_count: 1,
        guest_protocol_version: 1,
    };
    let overlay_device = DeviceState::new(
        DeviceKind::OverlayBlock,
        TransportState::default(),
        0,
        vec![QueueState {
            max_size: 16,
            ..QueueState::default()
        }],
        DeviceSpecific::Block(BlockState {
            capacity_sectors: overlay.size / 512,
            block_size: 4096,
            image_digest: SnapDigest::from_bytes(*overlay.digest.as_bytes()),
        }),
    )
    .expect("overlay device state")
    .encode();
    let sec = |role, payload: &[u8]| Section::new(role, payload.to_vec()).expect("section");
    SnapManifest::new(
        header,
        vec![
            sec(SectionRole::VmState, b"vm"),
            sec(SectionRole::Vcpu0, b"vcpu0"),
            sec(SectionRole::Irqchip, b"irqchip"),
            sec(SectionRole::IrqRouting, b"routing"),
            sec(SectionRole::KvmClock, b"clock"),
            sec(SectionRole::Device0, b"dev0"),
            sec(SectionRole::Device1, &overlay_device),
            sec(SectionRole::Device3, b"dev3"),
            sec(SectionRole::Device4, b"dev4"),
            sec(SectionRole::RepairPointMarker, b"repair-v1"),
        ],
    )
    .expect("snapshot manifest")
    .encode()
}

pub fn desc(blobs: &Path, role: ArtifactRole, bytes: &[u8]) -> ArtifactDescriptor {
    let digest = write_blob(blobs, bytes);
    ArtifactDescriptor {
        role,
        digest,
        size: u64::try_from(bytes.len()).expect("size"),
    }
}

pub fn write_blob(blobs: &Path, bytes: &[u8]) -> Sha256Digest {
    let digest = Sha256Digest::of(bytes);
    let hex = digest.to_string();
    let hex = hex.strip_prefix("sha256:").expect("hex");
    fs::write(blobs.join(hex), bytes).expect("write blob");
    digest
}

/// Writes the memory image of a machine that never ran, all of it a hole.
pub fn write_empty_memory(blobs: &Path, bytes: u64) -> ArtifactDescriptor {
    let mut hasher = Sha256::new();
    let zeros = [0_u8; 4096];
    for _ in 0..bytes / 4096 {
        hasher.update(zeros);
    }
    let digest = Sha256Digest::from_bytes(hasher.finalize().into());
    let hex = digest.to_string();
    let path = blobs.join(hex.strip_prefix("sha256:").expect("hex"));
    File::create(path)
        .and_then(|image| image.set_len(bytes))
        .expect("write memory image");
    ArtifactDescriptor {
        role: ArtifactRole::MemorySnapshot,
        digest,
        size: bytes,
    }
}
