#![allow(dead_code)]

mod images;

use std::{fs, path::PathBuf};

use soma::{GenerationId, NetworkPolicy, OciPlatform};
use soma_generation::{
    ArtifactDescriptor, ArtifactRole, CompilerProfile, GenerationManifest, Sha256Digest,
    SnapshotBinding, contracts, derive_generation_id, erofs,
    generation_manifest::{
        GuestAgentBinding, InitramfsBinding, KernelBinding, MachineShapeBinding, OverlayBinding,
        OverlayTemplate, PersistenceBinding, RepairBinding, RootBinding, SourceBinding,
        TemplateBinding, TreeBinding, encode_candidate, encode_manifest,
    },
    initramfs::{INITRAMFS_LAYOUT_VERSION, build_initramfs},
    overlay::{OVERLAY_UUID_DERIVATION_VERSION, overlay_feature_profile},
    template::{NetworkPolicyClass, network_policy_digest},
};

use super::generation::{kernel_config, synthetic_kernel};
use images::{
    build_snapshot_state, desc, minimal_erofs_image, minimal_root_tree_manifest, write_blob,
    write_empty_memory, write_sparse_ext4_blob,
};

const MIB: u64 = 1024 * 1024;
pub const EXT4_LOG_BLOCK_SIZE_4K: u32 = 2;
const OVERLAY_BYTES: u64 = 256 * MIB;
/// The memory of the machine every fixture declares, the least a profile admits.
pub const MEMORY_BYTES: u64 = 128 * MIB;

/// A real, self-contained certified Generation bundle that passes both `verify_generation` and
/// `admit_installed_generation` without needing external formatters or KVM.
pub struct CertifiedBundleFixture {
    _dir: tempfile::TempDir,
    pub bundle_dir: PathBuf,
    pub generation_id: GenerationId,
    pub oci_manifest_digest: Sha256Digest,
    pub reference: String,
    pub root_blob_hex: String,
}

impl CertifiedBundleFixture {
    /// Builds one complete certified Generation bundle seeded by `tag` so distinct fixtures yield
    /// distinct `GenerationId` and OCI manifest digests.
    pub fn build(tag: &[u8]) -> Self {
        Self::build_with(tag, EXT4_LOG_BLOCK_SIZE_4K, None, MEMORY_BYTES)
    }

    /// Builds the same self-consistent bundle with a chosen overlay `s_log_block_size`, and with a
    /// snapshot captured from `snapshot_candidate` instead of this bundle's own Candidate, on a
    /// machine of `captured_memory` bytes.
    pub fn build_with(
        tag: &[u8],
        overlay_log_block_size: u32,
        snapshot_candidate: Option<Sha256Digest>,
        captured_memory: u64,
    ) -> Self {
        let dir = tempfile::tempdir().expect("fixture tempdir");
        let bundle_dir = dir.path().join("bundle");
        let blobs = bundle_dir.join("store/v1/blobs/sha256");
        fs::create_dir_all(&blobs).expect("create store blobs dir");
        fs::create_dir_all(bundle_dir.join("store/v1/tmp")).expect("create store tmp dir");

        let profile = CompilerProfile::v1();
        let oci_manifest_digest = Sha256Digest::of(tag);
        let reference = format!("custom/fixture@{oci_manifest_digest}");

        let tree_bytes = minimal_root_tree_manifest();
        let tree_digest = write_blob(&blobs, &tree_bytes);

        let root_uuid = erofs::derive_root_uuid(&tree_digest);
        let root_bytes = minimal_erofs_image(root_uuid, profile.epoch);
        let root_desc = desc(&blobs, ArtifactRole::ErofsRoot, &root_bytes);

        let overlay_desc = write_sparse_ext4_blob(&blobs, OVERLAY_BYTES, overlay_log_block_size);
        let kernel_bytes = synthetic_kernel(Some(0x0100_0010), 0x0100_0000);
        let kernel_desc = desc(&blobs, ArtifactRole::Kernel, &kernel_bytes);
        let config_digest = Sha256Digest::of(kernel_config().as_bytes());

        let early_init = b"#!/bin/sh\nexec /bin/soma-guest-agent\n";
        let mut agent = b"soma-guest-agent-fixture:".to_vec();
        agent.extend_from_slice(tag);
        let initramfs_bytes =
            build_initramfs(early_init, &agent, None, profile.max_initramfs_bytes)
                .expect("build initramfs");
        let initramfs_desc = desc(&blobs, ArtifactRole::Initramfs, &initramfs_bytes);
        let agent_desc = desc(&blobs, ArtifactRole::GuestAgent, &agent);

        let mut manifest = base_manifest(
            &profile,
            oci_manifest_digest,
            TreeBinding {
                digest: tree_digest,
                size: u64::try_from(tree_bytes.len()).expect("tree size"),
            },
            root_desc,
            root_uuid,
            overlay_desc,
            kernel_desc,
            config_digest,
            initramfs_desc,
            Sha256Digest::of(early_init),
            agent_desc,
        );

        let candidate_bytes = encode_candidate(&manifest).expect("encode candidate");
        let candidate_digest = Sha256Digest::of(&candidate_bytes);
        fs::write(bundle_dir.join("candidate.somacan"), &candidate_bytes).expect("write candidate");

        let mem_desc = write_empty_memory(&blobs, captured_memory);
        let snap_overlay_bytes = vec![0x22_u8; 4096];
        let snap_overlay_desc = desc(&blobs, ArtifactRole::OverlaySnapshot, &snap_overlay_bytes);
        let state_bytes = build_snapshot_state(
            snapshot_candidate.unwrap_or(candidate_digest),
            mem_desc,
            snap_overlay_desc,
        );
        let state_desc = desc(&blobs, ArtifactRole::StateManifest, &state_bytes);

        manifest.snapshot = SnapshotBinding::Captured {
            format_version: contracts::SNAPSHOT_FORMAT_VERSION,
            memory: mem_desc,
            overlay: snap_overlay_desc,
            state: state_desc,
            capture_point_version: contracts::SNAPSHOT_CAPTURE_POINT_VERSION,
        };

        let ready_bytes = encode_manifest(&manifest).expect("encode ready manifest");
        let generation_id = derive_generation_id(&ready_bytes);
        let _ = write_blob(&blobs, &ready_bytes);
        fs::write(bundle_dir.join("generation.id"), generation_id.as_str()).expect("write id");
        fs::write(bundle_dir.join("reference"), &reference).expect("write reference");

        let root_blob_hex = root_desc
            .digest
            .to_string()
            .strip_prefix("sha256:")
            .expect("hex")
            .to_owned();
        Self {
            _dir: dir,
            bundle_dir,
            generation_id,
            oci_manifest_digest,
            reference,
            root_blob_hex,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn base_manifest(
    profile: &CompilerProfile,
    oci_manifest_digest: Sha256Digest,
    tree: TreeBinding,
    root_desc: ArtifactDescriptor,
    root_uuid: [u8; 16],
    overlay_desc: ArtifactDescriptor,
    kernel_desc: ArtifactDescriptor,
    config_digest: Sha256Digest,
    initramfs_desc: ArtifactDescriptor,
    early_init_digest: Sha256Digest,
    agent_desc: ArtifactDescriptor,
) -> GenerationManifest {
    let mut manifest = GenerationManifest {
        compiler_policy_version: profile.policy_version,
        source: SourceBinding {
            oci_manifest_digest,
            platform: OciPlatform::linux_amd64(),
        },
        tree,
        root: RootBinding {
            descriptor: root_desc,
            uuid: root_uuid,
            format_profile: erofs::EROFS_FORMAT_PROFILE.to_owned(),
            formatter_digest: Sha256Digest::of(b"fixture-erofs"),
            formatter_revision: erofs::EROFS_UTILS_REVISION.to_owned(),
            builder_environment_digest: Sha256Digest::of(b"fixture-builder"),
        },
        overlay: OverlayBinding {
            uuid_derivation_version: OVERLAY_UUID_DERIVATION_VERSION,
            feature_profile: overlay_feature_profile(),
            minimum_capacity: OVERLAY_BYTES,
            maximum_capacity: OVERLAY_BYTES,
            templates: vec![OverlayTemplate {
                capacity: OVERLAY_BYTES,
                descriptor: overlay_desc,
            }],
        },
        kernel: KernelBinding {
            descriptor: kernel_desc,
            elf_pvh_contract_version: soma_generation::kernel::ELF_PVH_CONTRACT_VERSION,
            config_digest,
            cpu_architecture: "x86_64".to_owned(),
        },
        initramfs: InitramfsBinding {
            descriptor: initramfs_desc,
            layout_version: INITRAMFS_LAYOUT_VERSION,
            early_init_digest,
        },
        guest_agent: GuestAgentBinding {
            descriptor: agent_desc,
            build_provenance: profile.guest_agent_provenance.clone(),
            application_protocol_version: profile.application_protocol_version,
            handshake_protocol_version: profile.handshake_protocol_version,
        },
        command_line: Vec::new(),
        machine_contract: contracts::machine_contract_v1(),
        device_contract: contracts::device_contract_v1(soma_kvm::DeviceSet::new(true, false)),
        cpu_template: contracts::cpu_template_v1(),
        shape: MachineShapeBinding {
            memory_bytes: MEMORY_BYTES,
            vcpu_count: 1,
            memory_slot_layout_version: contracts::memory_slot_layout_version(MEMORY_BYTES),
            launch_page_layout_version: contracts::LAUNCH_PAGE_LAYOUT_VERSION,
            hotplug_bytes: 0,
        },
        snapshot: SnapshotBinding::Absent,
        repair: RepairBinding {
            policy_version: contracts::REPAIR_POLICY_VERSION,
            readiness_command_digest: contracts::readiness_command_digest(),
        },
        template: TemplateBinding {
            writable_storage_bytes: OVERLAY_BYTES,
            network_policy_class: NetworkPolicyClass::Isolated,
            network_policy_digest: network_policy_digest(&NetworkPolicy::isolated()).expect("net"),
            workload_probe: None,
            ttl_seconds: 3600,
        },
        persistence: PersistenceBinding::default(),
        extra_volume_slots: 0,
    };
    let devices = manifest.device_set();
    manifest.device_contract = contracts::device_contract_v1(devices);
    manifest.command_line =
        contracts::kernel_command_line_for(devices, 1).expect("v1 kernel command line");
    manifest
}
