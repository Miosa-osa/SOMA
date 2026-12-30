//! A Generation that only its manifest describes, for tests of what a launch refuses before it
//! opens an artifact.

use std::path::PathBuf;

use soma::{GenerationId, NetworkPolicy, OciPlatform};
use soma_generation::{
    ArtifactDescriptor, ArtifactRole, GenerationManifest, Sha256Digest, SnapshotBinding, contracts,
    generation_manifest::{
        GuestAgentBinding, InitramfsBinding, KernelBinding, MachineShapeBinding, OverlayBinding,
        PersistenceBinding, RepairBinding, RootBinding, SourceBinding, TemplateBinding,
        TreeBinding,
    },
    template::{NetworkPolicyClass, network_policy_digest},
};

use super::PreparedGeneration;

const MIB: u64 = 1024 * 1024;

impl PreparedGeneration {
    /// One that cold boots 128 MiB and one vCPU with 256 MiB of storage and a volume of 1 GiB.
    /// None of its artifacts can be opened.
    pub(in crate::backend::kvm) fn unopenable_with_a_volume() -> Self {
        let digest = Sha256Digest::of(b"no artifact");
        let artifact = |role| ArtifactDescriptor {
            role,
            digest,
            size: 1,
        };
        let manifest = GenerationManifest {
            compiler_policy_version: 1,
            source: SourceBinding {
                oci_manifest_digest: digest,
                platform: OciPlatform::linux_amd64(),
            },
            tree: TreeBinding { digest, size: 1 },
            root: RootBinding {
                descriptor: artifact(ArtifactRole::ErofsRoot),
                uuid: [1; 16],
                format_profile: String::new(),
                formatter_digest: digest,
                formatter_revision: String::new(),
                builder_environment_digest: digest,
            },
            overlay: OverlayBinding {
                uuid_derivation_version: 1,
                feature_profile: String::new(),
                minimum_capacity: 256 * MIB,
                maximum_capacity: 256 * MIB,
                templates: Vec::new(),
            },
            kernel: KernelBinding {
                descriptor: artifact(ArtifactRole::Kernel),
                elf_pvh_contract_version: 1,
                config_digest: digest,
                cpu_architecture: "x86_64".to_owned(),
            },
            initramfs: InitramfsBinding {
                descriptor: artifact(ArtifactRole::Initramfs),
                layout_version: 1,
                early_init_digest: digest,
            },
            guest_agent: GuestAgentBinding {
                descriptor: artifact(ArtifactRole::GuestAgent),
                build_provenance: String::new(),
                application_protocol_version: 1,
                handshake_protocol_version: 1,
            },
            command_line: Vec::new(),
            machine_contract: contracts::machine_contract_v1(),
            device_contract: contracts::device_contract_v1(soma_kvm::DeviceSet::new(true, false)),
            cpu_template: contracts::cpu_template_v1(),
            shape: MachineShapeBinding {
                memory_bytes: 128 * MIB,
                vcpu_count: 1,
                memory_slot_layout_version: contracts::memory_slot_layout_version(128 * MIB),
                launch_page_layout_version: contracts::LAUNCH_PAGE_LAYOUT_VERSION,
                hotplug_bytes: 0,
            },
            snapshot: SnapshotBinding::Absent,
            repair: RepairBinding {
                policy_version: contracts::REPAIR_POLICY_VERSION,
                readiness_command_digest: contracts::readiness_command_digest(),
            },
            template: TemplateBinding {
                writable_storage_bytes: 256 * MIB,
                network_policy_class: NetworkPolicyClass::Isolated,
                network_policy_digest: network_policy_digest(&NetworkPolicy::isolated())
                    .expect("network"),
                workload_probe: None,
                ttl_seconds: 3600,
            },
            persistence: PersistenceBinding {
                enabled: true,
                size_class_gib: 1,
                ..PersistenceBinding::default()
            },
            extra_volume_slots: 0,
        };
        Self {
            store: PathBuf::new(),
            reference: String::new(),
            id: GenerationId::new(format!("sha256:{}", "1".repeat(64))).expect("digest"),
            manifest,
            artifacts: Vec::new(),
            admitted_stamps: Vec::new(),
        }
    }
}
