//! One canonical manifest the crate's own tests mutate field by field.
//!
//! The values match compiler profile v1 so a test only has to change the field it is about.

use soma::{NetworkPolicy, OciPlatform};
use soma_kvm::DeviceSet;

use super::{
    DEFAULT_VOLUME_CLASS_GIB, GenerationManifest, GuestAgentBinding, InitramfsBinding,
    KernelBinding, MachineShapeBinding, OverlayBinding, OverlayTemplate, PersistenceBinding,
    RepairBinding, RootBinding, STEP_A_PERSISTENCE_PATHS, SnapshotBinding, SourceBinding,
    TemplateBinding, TreeBinding,
};
use crate::generation::{
    artifacts::{ArtifactDescriptor, ArtifactRole, Sha256Digest},
    contracts,
    erofs::{self, derive_root_uuid},
    initramfs::INITRAMFS_LAYOUT_VERSION,
    kernel::ELF_PVH_CONTRACT_VERSION,
    overlay::{OVERLAY_UUID_DERIVATION_VERSION, overlay_feature_profile},
    template::{NetworkPolicyClass, network_policy_digest},
};

const MIB: u64 = 1024 * 1024;
/// The device set this fixture's own Template fields imply: writable storage and the
/// fail-closed isolated network policy, so an overlay device and no network device.
const DEVICES: DeviceSet = DeviceSet::new(true, false);

/// The device set this fixture's Template fields imply.
pub(crate) const fn devices() -> DeviceSet {
    DEVICES
}

pub(crate) fn digest(fill: u8) -> Sha256Digest {
    Sha256Digest::from_bytes([fill; 32])
}

pub(crate) fn descriptor(role: ArtifactRole, fill: u8, size: u64) -> ArtifactDescriptor {
    ArtifactDescriptor {
        role,
        digest: digest(fill),
        size,
    }
}

/// A manifest that satisfies every profile v1 compatibility rule.
pub(crate) fn profile_v1() -> GenerationManifest {
    let tree = TreeBinding {
        digest: digest(0x02),
        size: 3_678_098,
    };
    GenerationManifest {
        compiler_policy_version: 1,
        source: SourceBinding {
            oci_manifest_digest: digest(0x01),
            platform: OciPlatform::linux_amd64(),
        },
        tree,
        root: RootBinding {
            descriptor: descriptor(ArtifactRole::ErofsRoot, 0x03, 1_200_001_024),
            uuid: derive_root_uuid(&tree.digest),
            format_profile: erofs::EROFS_FORMAT_PROFILE.to_owned(),
            formatter_digest: digest(0x04),
            formatter_revision: erofs::EROFS_UTILS_REVISION.to_owned(),
            builder_environment_digest: digest(0x05),
        },
        overlay: OverlayBinding {
            uuid_derivation_version: OVERLAY_UUID_DERIVATION_VERSION,
            feature_profile: overlay_feature_profile(),
            minimum_capacity: 256 * MIB,
            maximum_capacity: 1024 * MIB,
            templates: vec![
                OverlayTemplate {
                    capacity: 256 * MIB,
                    descriptor: descriptor(ArtifactRole::OverlayTemplate, 0x05, 256 * MIB),
                },
                OverlayTemplate {
                    capacity: 1024 * MIB,
                    descriptor: descriptor(ArtifactRole::OverlayTemplate, 0x06, 1024 * MIB),
                },
            ],
        },
        kernel: KernelBinding {
            descriptor: descriptor(ArtifactRole::Kernel, 0x07, 9_000_000),
            elf_pvh_contract_version: ELF_PVH_CONTRACT_VERSION,
            config_digest: digest(0x08),
            cpu_architecture: "x86_64".to_owned(),
        },
        initramfs: InitramfsBinding {
            descriptor: descriptor(ArtifactRole::Initramfs, 0x09, 2_000_000),
            layout_version: INITRAMFS_LAYOUT_VERSION,
            early_init_digest: digest(0x0a),
        },
        guest_agent: GuestAgentBinding {
            descriptor: descriptor(ArtifactRole::GuestAgent, 0x0b, 1_500_000),
            build_provenance: "soma-guest-agent:test".to_owned(),
            application_protocol_version: 1,
            handshake_protocol_version: 1,
        },
        command_line: contracts::kernel_command_line_v1(DEVICES),
        machine_contract: contracts::machine_contract_v1(),
        device_contract: contracts::device_contract_v1(DEVICES),
        cpu_template: contracts::cpu_template_v1(),
        shape: MachineShapeBinding {
            memory_bytes: 512 * MIB,
            vcpu_count: 1,
            memory_slot_layout_version: contracts::MEMORY_SLOT_LAYOUT_VERSION,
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
                .expect("the isolated policy serializes"),
            workload_probe: None,
            ttl_seconds: 3600,
        },
        persistence: PersistenceBinding::default(),
        extra_volume_slots: 0,
    }
}

/// A manifest that satisfies every profile v2 compatibility rule.
///
/// It is the version 1 fixture with the three things version 2 changes: the compiler-policy
/// version, the machine contract and its command line, and a shape at the version 2 ceiling
/// whose RAM is split around the MMIO hole.
pub(crate) fn profile_v2() -> GenerationManifest {
    let mut manifest = profile_v1();
    manifest.compiler_policy_version = 2;
    manifest.command_line = contracts::kernel_command_line_v2(DEVICES);
    manifest.machine_contract = contracts::machine_contract_v2();
    manifest.shape = MachineShapeBinding {
        memory_bytes: 16 * 1024 * MIB,
        vcpu_count: 8,
        memory_slot_layout_version: contracts::memory_slot_layout_version(16 * 1024 * MIB),
        launch_page_layout_version: contracts::LAUNCH_PAGE_LAYOUT_VERSION,
        hotplug_bytes: 0,
    };
    manifest
}

/// A manifest that satisfies every profile v3 compatibility rule: the version 2 fixture under
/// policy version 3 and the machine contract that adds the virtio-mem device.
pub(crate) fn profile_v3() -> GenerationManifest {
    let mut manifest = profile_v2();
    manifest.compiler_policy_version = 3;
    manifest.machine_contract = contracts::machine_contract_v3();
    // The machine contract decides the memory device, so the set is derived after it is set: the
    // fixture takes the same set the compiler and the verifier take, the manifest's own.
    let devices = manifest.device_set();
    manifest.command_line = contracts::kernel_command_line_for(devices, 3)
        .expect("machine contract version 3 has a command line");
    manifest.device_contract = contracts::device_contract_v1(devices);
    // Eight gigabytes at boot and a gigabyte it can grow by: within the contract's ceiling.
    manifest.shape.memory_bytes = 8 * 1024 * MIB;
    manifest.shape.memory_slot_layout_version =
        contracts::memory_slot_layout_version(manifest.shape.memory_bytes);
    manifest.shape.hotplug_bytes = 1024 * MIB;
    manifest
}

/// A manifest that satisfies every profile v4 compatibility rule: the version 3 fixture under
/// policy version 4, which is the first policy that writes the durable data volume group.
pub(crate) fn profile_v4() -> GenerationManifest {
    let mut manifest = profile_v3();
    manifest.compiler_policy_version = 4;
    manifest.persistence = PersistenceBinding {
        size_class_gib: DEFAULT_VOLUME_CLASS_GIB,
        enabled: true,
        paths: STEP_A_PERSISTENCE_PATHS
            .iter()
            .map(|path| (*path).to_owned())
            .collect(),
    };
    // The persistence binding comes first: it is what puts the volume in the set the command line
    // and the device contract are composed from, so the fixture derives both from the manifest's
    // own fields exactly as the compiler does, and a manifest that could not verify against its
    // own device set cannot be built here either.
    let devices = manifest.device_set();
    manifest.command_line =
        contracts::kernel_command_line_for(devices, 3).expect("machine contract 3 has a line");
    manifest.device_contract = contracts::device_contract_v1(devices);
    manifest
}

/// A captured snapshot binding a certification token can carry.
pub(crate) fn captured_snapshot() -> SnapshotBinding {
    SnapshotBinding::Captured {
        format_version: contracts::SNAPSHOT_FORMAT_VERSION,
        memory: descriptor(ArtifactRole::MemorySnapshot, 0x20, 512 * MIB),
        overlay: descriptor(ArtifactRole::OverlaySnapshot, 0x22, 256 * MIB),
        state: descriptor(ArtifactRole::StateManifest, 0x21, 4096),
        capture_point_version: contracts::SNAPSHOT_CAPTURE_POINT_VERSION,
    }
}
