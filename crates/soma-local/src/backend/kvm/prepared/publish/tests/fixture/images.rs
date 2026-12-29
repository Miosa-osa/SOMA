//! Minimal synthetic artifact images for Linux `x86_64` `soma-local` publish tests.

use std::{
    fs::{self, File},
    io::{Seek as _, SeekFrom, Write as _},
    path::Path,
};

use sha2::{Digest as _, Sha256};
use soma_generation::{
    ArtifactDescriptor, ArtifactRole, Sha256Digest, erofs,
    kernel_config::REQUIRED_BUILTIN,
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

pub(super) fn root_tree_manifest() -> Vec<u8> {
    let mut out = Vec::from(*b"SOMARFS\0");
    out.extend_from_slice(&1_u16.to_be_bytes());
    out.extend_from_slice(&1_u16.to_be_bytes());
    out.extend_from_slice(&1_u32.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.push(1);
    out.extend_from_slice(&0o755_u32.to_be_bytes());
    out.extend_from_slice(&[0_u8; 20]);
    out
}

pub(super) fn erofs_image(uuid: [u8; 16], epoch: u64) -> Vec<u8> {
    let mut img = vec![0_u8; 8192];
    let sb = &mut img[1024..1152];
    sb[0..4].copy_from_slice(&0xE0F5_E1E2_u32.to_le_bytes());
    sb[12] = 12;
    sb[16..24].copy_from_slice(&1_u64.to_le_bytes());
    sb[24..32].copy_from_slice(&epoch.to_le_bytes());
    sb[40..44].copy_from_slice(&1_u32.to_le_bytes());
    sb[48..64].copy_from_slice(&uuid);
    sb[64..64 + erofs::EROFS_VOLUME_LABEL.len()]
        .copy_from_slice(erofs::EROFS_VOLUME_LABEL.as_bytes());
    img[4096 + 4..4096 + 6].copy_from_slice(&(0o040_000_u16 | 0o755).to_le_bytes());
    img[4096 + 6..4096 + 8].copy_from_slice(&2_u16.to_le_bytes());
    img
}

pub(super) fn pvh_kernel() -> Vec<u8> {
    let mut notes = Vec::new();
    notes.extend_from_slice(&4_u32.to_le_bytes());
    notes.extend_from_slice(&4_u32.to_le_bytes());
    notes.extend_from_slice(&18_u32.to_le_bytes());
    notes.extend_from_slice(b"Xen\0");
    notes.extend_from_slice(&0x0100_0010_u32.to_le_bytes());
    let code = vec![0x90_u8; 64];
    let load_paddr = 0x0100_0000_u64;
    let code_off = 64_u64 + 56 * 2;
    let notes_off = code_off + code.len() as u64;
    let mut elf = Vec::from(*b"\x7fELF");
    elf.extend_from_slice(&[2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    elf.extend_from_slice(&2_u16.to_le_bytes());
    elf.extend_from_slice(&0x3e_u16.to_le_bytes());
    elf.extend_from_slice(&1_u32.to_le_bytes());
    elf.extend_from_slice(&load_paddr.to_le_bytes());
    elf.extend_from_slice(&64_u64.to_le_bytes());
    elf.extend_from_slice(&0_u64.to_le_bytes());
    elf.extend_from_slice(&0_u32.to_le_bytes());
    elf.extend_from_slice(&64_u16.to_le_bytes());
    elf.extend_from_slice(&56_u16.to_le_bytes());
    elf.extend_from_slice(&2_u16.to_le_bytes());
    elf.extend_from_slice(&64_u16.to_le_bytes());
    elf.extend_from_slice(&0_u32.to_le_bytes());
    for (kf, layout) in [
        ([1_u32, 5], [code_off, load_paddr, code.len() as u64, 4096]),
        (
            [4, 4],
            [notes_off, 0, notes.len() as u64, notes.len() as u64],
        ),
    ] {
        elf.extend_from_slice(&kf[0].to_le_bytes());
        elf.extend_from_slice(&kf[1].to_le_bytes());
        elf.extend_from_slice(&layout[0].to_le_bytes());
        elf.extend_from_slice(&layout[1].to_le_bytes());
        elf.extend_from_slice(&layout[1].to_le_bytes());
        elf.extend_from_slice(&layout[2].to_le_bytes());
        elf.extend_from_slice(&layout[3].to_le_bytes());
        elf.extend_from_slice(&4096_u64.to_le_bytes());
    }
    elf.extend_from_slice(&code);
    elf.extend_from_slice(&notes);
    elf
}

pub(super) fn kernel_config() -> String {
    let mut text = String::from("CONFIG_PHYSICAL_START=0x1000000\n");
    for sym in REQUIRED_BUILTIN {
        text.push_str(sym);
        text.push_str("=y\n");
    }
    text.push_str("# CONFIG_MODULES is not set\nCONFIG_PCI=n\n");
    text
}

pub(super) fn write_ext4_blob(blobs: &Path, capacity: u64) -> ArtifactDescriptor {
    let mut sb = [0_u8; 1024];
    let blocks = capacity / 4096;
    sb[0x04..0x08].copy_from_slice(&u32::try_from(blocks).expect("blocks").to_le_bytes());
    sb[0x18..0x1c].copy_from_slice(&2_u32.to_le_bytes());
    sb[0x38..0x3a].copy_from_slice(&0xEF53_u16.to_le_bytes());
    sb[0x58..0x5a].copy_from_slice(&256_u16.to_le_bytes());
    sb[0x68..0x78].copy_from_slice(&derive_overlay_uuid(capacity));
    sb[0x78..0x78 + OVERLAY_VOLUME_LABEL.len()].copy_from_slice(OVERLAY_VOLUME_LABEL.as_bytes());
    sb[0xec..0xfc].copy_from_slice(&derive_overlay_hash_seed(capacity));

    let mut hasher = Sha256::new();
    let zeros = vec![0_u8; 64 * 1024];
    hasher.update(&zeros[..1024]);
    hasher.update(sb);
    let mut rem = capacity - 2048;
    while rem > 0 {
        let n = usize::try_from(rem.min(zeros.len() as u64)).expect("chunk");
        hasher.update(&zeros[..n]);
        rem -= n as u64;
    }
    let mut out = [0_u8; 32];
    out.copy_from_slice(hasher.finalize().as_ref());
    let digest = Sha256Digest::from_bytes(out);
    let hex = digest.to_string();
    let mut file =
        File::create(blobs.join(hex.strip_prefix("sha256:").expect("hex"))).expect("ext4");
    file.set_len(capacity).expect("len");
    file.seek(SeekFrom::Start(1024)).expect("seek");
    file.write_all(&sb).expect("sb");
    file.sync_all().expect("sync");
    ArtifactDescriptor {
        role: ArtifactRole::OverlayTemplate,
        digest,
        size: capacity,
    }
}

pub(super) fn snapshot_state(
    cand: Sha256Digest,
    mem: ArtifactDescriptor,
    ov: ArtifactDescriptor,
) -> Vec<u8> {
    let header = ManifestHeader {
        architecture: Architecture::X86_64,
        page_size: PageSize::FOUR_KIB,
        candidate_id: SnapCandidateId::new(*cand.as_bytes()).expect("cand"),
        machine_contract: SnapDigest::of(b"mc"),
        device_contract: SnapDigest::of(b"dc"),
        cpu_template: SnapDigest::of(b"cpu"),
        host: HostRequirements::new(12, vec![HostCapability::UserMemory], 1).expect("host"),
        memory: MemoryDescriptor::new(
            SnapDigest::from_bytes(*mem.digest.as_bytes()),
            mem.size,
            4096,
        )
        .expect("mem"),
        vcpu_count: 1,
        guest_protocol_version: 1,
    };
    let dev1 = DeviceState::new(
        DeviceKind::OverlayBlock,
        TransportState::default(),
        0,
        vec![QueueState {
            max_size: 16,
            ..QueueState::default()
        }],
        DeviceSpecific::Block(BlockState {
            capacity_sectors: ov.size / 512,
            block_size: 4096,
            image_digest: SnapDigest::from_bytes(*ov.digest.as_bytes()),
        }),
    )
    .expect("dev1")
    .encode();
    let sec = |role, p: &[u8]| Section::new(role, p.to_vec()).expect("sec");
    SnapManifest::new(
        header,
        vec![
            sec(SectionRole::VmState, b"vm"),
            sec(SectionRole::Vcpu0, b"v0"),
            sec(SectionRole::Irqchip, b"iq"),
            sec(SectionRole::IrqRouting, b"ir"),
            sec(SectionRole::KvmClock, b"ck"),
            sec(SectionRole::Device0, b"d0"),
            sec(SectionRole::Device1, &dev1),
            sec(SectionRole::Device3, b"d3"),
            sec(SectionRole::Device4, b"d4"),
            sec(SectionRole::RepairPointMarker, b"rp"),
        ],
    )
    .expect("snap")
    .encode()
}

pub(super) fn desc(blobs: &Path, role: ArtifactRole, bytes: &[u8]) -> ArtifactDescriptor {
    ArtifactDescriptor {
        role,
        digest: write_blob(blobs, bytes),
        size: u64::try_from(bytes.len()).expect("len"),
    }
}

pub(super) fn write_blob(blobs: &Path, bytes: &[u8]) -> Sha256Digest {
    let digest = Sha256Digest::of(bytes);
    let hex = digest.to_string();
    fs::write(blobs.join(hex.strip_prefix("sha256:").expect("hex")), bytes).expect("blob");
    digest
}

/// Writes the memory image of a machine that never ran, all of it a hole.
pub(super) fn write_empty_memory(blobs: &Path, bytes: u64) -> ArtifactDescriptor {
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
