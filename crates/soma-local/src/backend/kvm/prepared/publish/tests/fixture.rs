//! Minimal real certified Generation bundle builder for Linux `x86_64` `soma-local` publish tests.

mod images;

use std::{fs, path::PathBuf};

use soma::{GenerationId, NetworkPolicy, OciPlatform};
use soma_generation::{
    ArtifactRole, CompilerProfile, GenerationManifest, Sha256Digest, SnapshotBinding, contracts,
    derive_generation_id, erofs,
    generation_manifest::{
        GuestAgentBinding, InitramfsBinding, KernelBinding, MachineShapeBinding, OverlayBinding,
        OverlayTemplate, PersistenceBinding, RepairBinding, RootBinding, SourceBinding,
        TemplateBinding, TreeBinding, encode_candidate, encode_manifest,
    },
    initramfs::{INITRAMFS_LAYOUT_VERSION, build_initramfs},
    kernel::ELF_PVH_CONTRACT_VERSION,
    overlay::{OVERLAY_UUID_DERIVATION_VERSION, overlay_feature_profile},
    template::{NetworkPolicyClass, network_policy_digest},
};

use images::{
    desc, erofs_image, kernel_config, pvh_kernel, root_tree_manifest, snapshot_state, write_blob,
    write_empty_memory, write_ext4_blob,
};

const MIB: u64 = 1024 * 1024;
const OVERLAY_BYTES: u64 = 256 * MIB;
const MEMORY_BYTES: u64 = 128 * MIB;

pub(super) struct BundleFixture {
    _dir: tempfile::TempDir,
    pub(super) bundle_dir: PathBuf,
    pub(super) reference: String,
    pub(super) generation_id: GenerationId,
}

impl BundleFixture {
    pub(super) fn build(tag: &[u8], reference_override: Option<&str>) -> Self {
        Self::certified_from(tag, reference_override, Sha256Digest::of(tag))
    }

    /// A bundle whose manifest records `oci_digest` as the OCI manifest it was compiled from.
    pub(super) fn certified_from(
        tag: &[u8],
        reference_override: Option<&str>,
        oci_digest: Sha256Digest,
    ) -> Self {
        let dir = tempfile::tempdir().expect("fixture dir");
        let bundle_dir = dir.path().join("bundle");
        let blobs = bundle_dir.join("store/v1/blobs/sha256");
        fs::create_dir_all(&blobs).expect("blobs dir");
        fs::create_dir_all(bundle_dir.join("store/v1/tmp")).expect("tmp dir");

        let profile = CompilerProfile::v1();
        let reference = reference_override.map_or_else(
            || format!("custom/local-fixture@{oci_digest}"),
            str::to_owned,
        );

        let tree_bytes = root_tree_manifest();
        let tree_digest = write_blob(&blobs, &tree_bytes);
        let root_uuid = erofs::derive_root_uuid(&tree_digest);
        let root_desc = desc(
            &blobs,
            ArtifactRole::ErofsRoot,
            &erofs_image(root_uuid, profile.epoch),
        );
        let overlay_desc = write_ext4_blob(&blobs, OVERLAY_BYTES);
        let kernel_desc = desc(&blobs, ArtifactRole::Kernel, &pvh_kernel());
        let config_digest = Sha256Digest::of(kernel_config().as_bytes());

        let early_init = b"#!/bin/sh\nexec /bin/soma-guest-agent\n";
        let mut agent = b"soma-guest-agent-local:".to_vec();
        agent.extend_from_slice(tag);
        let initramfs = build_initramfs(early_init, &agent, None, profile.max_initramfs_bytes)
            .expect("initramfs");
        let initramfs_desc = desc(&blobs, ArtifactRole::Initramfs, &initramfs);
        let agent_desc = desc(&blobs, ArtifactRole::GuestAgent, &agent);

        let mut manifest = build_manifest(
            &profile,
            oci_digest,
            TreeBinding {
                digest: tree_digest,
                size: u64::try_from(tree_bytes.len()).expect("len"),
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

        let cand_bytes = encode_candidate(&manifest).expect("candidate");
        let cand_digest = Sha256Digest::of(&cand_bytes);
        fs::write(bundle_dir.join("candidate.somacan"), &cand_bytes).expect("write cand");

        let mem_desc = write_empty_memory(&blobs, MEMORY_BYTES);
        let ov_desc = desc(&blobs, ArtifactRole::OverlaySnapshot, &vec![0x22_u8; 4096]);
        let st_desc = desc(
            &blobs,
            ArtifactRole::StateManifest,
            &snapshot_state(cand_digest, mem_desc, ov_desc),
        );
        manifest.snapshot = SnapshotBinding::Captured {
            format_version: contracts::SNAPSHOT_FORMAT_VERSION,
            memory: mem_desc,
            overlay: ov_desc,
            state: st_desc,
            capture_point_version: contracts::SNAPSHOT_CAPTURE_POINT_VERSION,
        };
        let ready = encode_manifest(&manifest).expect("ready");
        let generation_id = derive_generation_id(&ready);
        let _ = write_blob(&blobs, &ready);
        fs::write(bundle_dir.join("generation.id"), generation_id.as_str()).expect("id");
        fs::write(bundle_dir.join("reference"), &reference).expect("ref");
        Self {
            _dir: dir,
            bundle_dir,
            reference,
            generation_id,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_manifest(
    profile: &CompilerProfile,
    oci_digest: Sha256Digest,
    tree: TreeBinding,
    root_desc: soma_generation::ArtifactDescriptor,
    root_uuid: [u8; 16],
    overlay_desc: soma_generation::ArtifactDescriptor,
    kernel_desc: soma_generation::ArtifactDescriptor,
    config_digest: Sha256Digest,
    initramfs_desc: soma_generation::ArtifactDescriptor,
    early_init_digest: Sha256Digest,
    agent_desc: soma_generation::ArtifactDescriptor,
) -> GenerationManifest {
    let mut manifest = GenerationManifest {
        compiler_policy_version: profile.policy_version,
        source: SourceBinding {
            oci_manifest_digest: oci_digest,
            platform: OciPlatform::linux_amd64(),
        },
        tree,
        root: RootBinding {
            descriptor: root_desc,
            uuid: root_uuid,
            format_profile: erofs::EROFS_FORMAT_PROFILE.to_owned(),
            formatter_digest: Sha256Digest::of(b"local-erofs"),
            formatter_revision: erofs::EROFS_UTILS_REVISION.to_owned(),
            builder_environment_digest: Sha256Digest::of(b"local-builder"),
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
            elf_pvh_contract_version: ELF_PVH_CONTRACT_VERSION,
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
    manifest.command_line = contracts::kernel_command_line_for(devices, 1).expect("cmdline");
    manifest
}
