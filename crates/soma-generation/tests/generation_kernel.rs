mod support;

use soma_generation::{
    CompileErrorKind, CompilePhase, Sha256Digest,
    kernel::{MINIMUM_LOAD_PADDR, verify_kernel},
    verify_kernel_config, verify_kernel_config_for,
};
use support::generation::{kernel_config, synthetic_kernel};

const PH_NOTE_FILESZ: usize = 64 + 56 + 32;
const PH_NOTE_MEMSZ: usize = 64 + 56 + 40;

#[test]
fn kernel_with_pvh_note_inside_executable_segment_is_accepted() {
    let bytes = synthetic_kernel(Some(0x0100_0010), MINIMUM_LOAD_PADDR);
    let kernel = verify_kernel(&bytes).unwrap();
    assert_eq!(kernel.pvh_entry, 0x0100_0010);
    assert_eq!(kernel.segments.len(), 1);
    assert_eq!(kernel.segments[0].paddr, MINIMUM_LOAD_PADDR);
    assert!(kernel.segments[0].executable);
    assert_eq!(kernel.digest, Sha256Digest::of(&bytes));
    assert_eq!(kernel.size, bytes.len() as u64);
}

#[test]
fn kernel_without_pvh_note_is_rejected() {
    let error = verify_kernel(&synthetic_kernel(None, MINIMUM_LOAD_PADDR)).unwrap_err();
    assert_eq!(error.phase(), CompilePhase::VerifyKernel);
    assert_eq!(error.kind(), CompileErrorKind::Integrity);
}

#[test]
fn kernel_entry_outside_executable_segment_is_rejected() {
    let error =
        verify_kernel(&synthetic_kernel(Some(0x0200_0000), MINIMUM_LOAD_PADDR)).unwrap_err();
    assert_eq!(error.kind(), CompileErrorKind::Integrity);
}

#[test]
fn kernel_segment_below_minimum_load_address_is_rejected() {
    let error = verify_kernel(&synthetic_kernel(Some(0x0010_0010), 0x0010_0000)).unwrap_err();
    assert_eq!(error.kind(), CompileErrorKind::Integrity);
}

#[test]
fn kernel_with_two_pvh_notes_is_rejected() {
    let mut bytes = synthetic_kernel(Some(0x0100_0010), MINIMUM_LOAD_PADDR);
    let note = bytes[bytes.len() - 20..].to_vec();
    bytes.extend_from_slice(&note);
    bytes[PH_NOTE_FILESZ..PH_NOTE_FILESZ + 8].copy_from_slice(&40_u64.to_le_bytes());
    bytes[PH_NOTE_MEMSZ..PH_NOTE_MEMSZ + 8].copy_from_slice(&40_u64.to_le_bytes());
    assert_eq!(
        verify_kernel(&bytes).unwrap_err().kind(),
        CompileErrorKind::Integrity
    );
}

#[test]
fn non_executable_or_foreign_elf_is_unsupported() {
    let mut dynamic = synthetic_kernel(Some(0x0100_0010), MINIMUM_LOAD_PADDR);
    dynamic[16] = 3;
    assert_eq!(
        verify_kernel(&dynamic).unwrap_err().kind(),
        CompileErrorKind::Unsupported
    );
    let mut arm = synthetic_kernel(Some(0x0100_0010), MINIMUM_LOAD_PADDR);
    arm[18] = 0xb7;
    assert_eq!(
        verify_kernel(&arm).unwrap_err().kind(),
        CompileErrorKind::Unsupported
    );
    let mut class32 = synthetic_kernel(Some(0x0100_0010), MINIMUM_LOAD_PADDR);
    class32[4] = 1;
    assert_eq!(
        verify_kernel(&class32).unwrap_err().kind(),
        CompileErrorKind::Unsupported
    );
}

#[test]
fn truncated_or_garbage_elf_is_invalid() {
    let bytes = synthetic_kernel(Some(0x0100_0010), MINIMUM_LOAD_PADDR);
    assert_eq!(
        verify_kernel(&bytes[..100]).unwrap_err().kind(),
        CompileErrorKind::InvalidInput
    );
    assert_eq!(
        verify_kernel(b"not an elf").unwrap_err().kind(),
        CompileErrorKind::InvalidInput
    );
    let mut overflow = bytes.clone();
    overflow[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(verify_kernel(&overflow).is_err());
}

#[test]
fn kernel_config_requirements_are_enforced() {
    let good = kernel_config();
    let verified = verify_kernel_config(good.as_bytes()).unwrap();
    assert_eq!(verified.digest, Sha256Digest::of(good.as_bytes()));

    let missing = good.replace("CONFIG_EROFS_FS=y\n", "");
    assert_eq!(
        verify_kernel_config(missing.as_bytes()).unwrap_err().kind(),
        CompileErrorKind::Unsupported
    );
    let module = good.replace("CONFIG_EROFS_FS=y\n", "CONFIG_EROFS_FS=m\n");
    assert_eq!(
        verify_kernel_config(module.as_bytes()).unwrap_err().kind(),
        CompileErrorKind::Unsupported
    );
    let forbidden = format!("{good}CONFIG_PCI=y\n");
    assert_eq!(
        verify_kernel_config(forbidden.as_bytes())
            .unwrap_err()
            .kind(),
        CompileErrorKind::Unsupported
    );
    let relocated = good.replace("0x1000000", "0x200000");
    assert_eq!(
        verify_kernel_config(relocated.as_bytes())
            .unwrap_err()
            .kind(),
        CompileErrorKind::Unsupported
    );
    let malformed = format!("{good}garbage line\n");
    assert_eq!(
        verify_kernel_config(malformed.as_bytes())
            .unwrap_err()
            .kind(),
        CompileErrorKind::InvalidInput
    );
}

#[test]
fn memory_hotplug_is_admitted_only_as_live_resize() {
    let good = kernel_config();
    // A kernel without hotplug verifies as it always did.
    assert!(verify_kernel_config(good.as_bytes()).is_ok());

    let resize = format!(
        "{good}CONFIG_MEMORY_HOTPLUG=y\nCONFIG_MEMORY_HOTREMOVE=y\nCONFIG_MIGRATION=y\nCONFIG_VIRTIO_MEM=y\n"
    );
    let verified = verify_kernel_config(resize.as_bytes()).unwrap();
    assert_eq!(verified.digest, Sha256Digest::of(resize.as_bytes()));

    // Hotplug with any of its companions missing is refused: it would add a surface with no
    // device to use it or no way to give the memory back.
    for missing in [
        "CONFIG_MEMORY_HOTREMOVE",
        "CONFIG_MIGRATION",
        "CONFIG_VIRTIO_MEM",
    ] {
        let partial = resize.replace(&format!("{missing}=y\n"), "");
        assert_eq!(
            verify_kernel_config(partial.as_bytes()).unwrap_err().kind(),
            CompileErrorKind::Unsupported,
            "hotplug without {missing} must be refused"
        );
    }
    let hotplug_alone = format!("{good}CONFIG_MEMORY_HOTPLUG=y\n");
    assert_eq!(
        verify_kernel_config(hotplug_alone.as_bytes())
            .unwrap_err()
            .kind(),
        CompileErrorKind::Unsupported
    );

    // The resize kernel is still a no-PCI, no-ACPI kernel.
    let with_pci = format!("{resize}CONFIG_PCI=y\n");
    assert_eq!(
        verify_kernel_config(with_pci.as_bytes())
            .unwrap_err()
            .kind(),
        CompileErrorKind::Unsupported
    );
    let with_balloon = format!("{resize}CONFIG_VIRTIO_BALLOON=y\n");
    assert_eq!(
        verify_kernel_config(with_balloon.as_bytes())
            .unwrap_err()
            .kind(),
        CompileErrorKind::Unsupported
    );
}

#[test]
fn the_pinned_kernel_configs_verify() {
    // The real configs this repository pins, v1 and large, are the ones a Generation is built
    // from, so they must pass the same check a compile applies.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel");
    for name in [
        "config-x86_64-soma-v1",
        "config-x86_64-soma-large",
        "config-x86_64-soma-desktop",
    ] {
        let text = std::fs::read(root.join(name)).unwrap();
        verify_kernel_config(&text).unwrap_or_else(|error| panic!("{name}: {error:?}"));
    }
}

#[test]
fn a_live_resize_policy_requires_the_memory_device_driver() {
    let good = kernel_config();
    let resize = format!(
        "{good}CONFIG_MEMORY_HOTPLUG=y\nCONFIG_MEMORY_HOTREMOVE=y\nCONFIG_MIGRATION=y\nCONFIG_VIRTIO_MEM=y\n"
    );
    // Policies 3 and 4 describe a machine with the memory device.
    assert!(verify_kernel_config_for(3, 1, resize.as_bytes()).is_ok());
    assert!(verify_kernel_config_for(4, 1, resize.as_bytes()).is_ok());
    for policy in [3_u16, 4] {
        assert_eq!(
            verify_kernel_config_for(policy, 1, good.as_bytes())
                .unwrap_err()
                .kind(),
            CompileErrorKind::Unsupported,
            "policy {policy} must refuse a kernel with no hotplug"
        );
    }
    for missing in [
        "CONFIG_MEMORY_HOTPLUG",
        "CONFIG_MEMORY_HOTREMOVE",
        "CONFIG_MIGRATION",
        "CONFIG_VIRTIO_MEM",
    ] {
        let partial = resize.replace(&format!("{missing}=y\n"), "");
        assert_eq!(
            verify_kernel_config_for(3, 1, partial.as_bytes())
                .unwrap_err()
                .kind(),
            CompileErrorKind::Unsupported,
            "policy 3 without {missing} must be refused"
        );
    }
    // Earlier policies are unchanged: a kernel with no hotplug still verifies, and one with the
    // live-resize facilities does too.
    for policy in [0_u16, 1, 2] {
        assert!(verify_kernel_config_for(policy, 1, good.as_bytes()).is_ok());
        assert!(verify_kernel_config_for(policy, 1, resize.as_bytes()).is_ok());
    }
    assert!(verify_kernel_config(good.as_bytes()).is_ok());
}

#[test]
fn a_sixteen_processor_machine_requires_a_wide_kernel() {
    let good = kernel_config();
    let legacy = format!("{good}CONFIG_NR_CPUS=8\n");
    let wide = format!("{good}CONFIG_NR_CPUS=16\n");
    assert!(verify_kernel_config_for(2, 1, legacy.as_bytes()).is_ok());
    for policy in 5..=9 {
        // The rule follows the machine: a kernel for eight processors runs up to eight.
        assert!(verify_kernel_config_for(policy, 8, legacy.as_bytes()).is_ok());
        for (vcpus, config) in [(9, &legacy), (16, &legacy), (1, &good)] {
            assert_eq!(
                verify_kernel_config_for(policy, vcpus, config.as_bytes())
                    .unwrap_err()
                    .kind(),
                CompileErrorKind::Unsupported,
            );
        }
        assert!(verify_kernel_config_for(policy, 16, wide.as_bytes()).is_ok());
    }
}

#[test]
fn docker_and_os_capability_kernel_options_are_required() {
    let good = kernel_config();
    for symbol in [
        "CONFIG_VETH",
        "CONFIG_BRIDGE",
        "CONFIG_BRIDGE_NETFILTER",
        "CONFIG_NF_TABLES",
        "CONFIG_NF_TABLES_INET",
        "CONFIG_NFT_NAT",
        "CONFIG_NFT_MASQ",
        "CONFIG_NFT_CT",
        "CONFIG_NFT_LIMIT",
        "CONFIG_IP_NF_IPTABLES",
        "CONFIG_IP_NF_FILTER",
        "CONFIG_IP_NF_NAT",
        "CONFIG_IP_NF_TARGET_MASQUERADE",
        "CONFIG_NETFILTER_XT_MATCH_CONNTRACK",
        "CONFIG_NETFILTER_XT_MATCH_ADDRTYPE",
        "CONFIG_TUN",
        "CONFIG_FUSE_FS",
        "CONFIG_BLK_DEV_LOOP",
        "CONFIG_USER_NS",
        "CONFIG_CGROUPS",
        "CONFIG_CGROUP_PIDS",
        "CONFIG_MEMCG",
        "CONFIG_OVERLAY_FS",
    ] {
        let missing = good.replace(&format!("{symbol}=y\n"), "");
        assert_eq!(
            verify_kernel_config(missing.as_bytes()).unwrap_err().kind(),
            CompileErrorKind::Unsupported,
            "missing {symbol} must be rejected"
        );
    }
}
