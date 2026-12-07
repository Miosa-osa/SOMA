use std::time::Duration;

use kvm_bindings::Msrs;
use kvm_ioctls::Kvm;

use super::*;
use crate::snapshot::kvm_state::MsrEntry;

#[test]
fn device_attr_requests_match_linux_x86_64_abi() {
    assert_eq!(std::mem::size_of::<kvm_device_attr>(), 24);
    assert_eq!(kvm_set_device_attr_request(), 0x4018_aee1);
    assert_eq!(kvm_get_device_attr_request(), 0x4018_aee2);
    assert_eq!(KVM_VCPU_TSC_CTRL, 0);
    assert_eq!(KVM_VCPU_TSC_OFFSET, 0);
}

#[test]
fn secondary_msr_entries_drops_ia32_tsc_and_aligns_tsc_adjust() {
    let msrs = MsrEntries::new(vec![
        MsrEntry {
            index: MSR_IA32_TSC,
            value: 1_000_000,
        },
        MsrEntry {
            index: MSR_IA32_TSC_ADJUST,
            value: 42,
        },
        MsrEntry {
            index: 0x0000_0048,
            value: 7,
        },
        MsrEntry {
            index: 0x0000_06e0,
            value: 2_000_000,
        },
    ])
    .expect("unique MSRs");

    let aligned = secondary_msr_entries(&msrs, Some(99));
    let pairs: Vec<(u32, u64)> = aligned.iter().map(|e| (e.index, e.data)).collect();
    assert_eq!(
        pairs,
        vec![
            (MSR_IA32_TSC_ADJUST, 99),
            (0x0000_0048, 7),
            (0x0000_06e0, 2_000_000)
        ]
    );

    let preserved = secondary_msr_entries(&msrs, None);
    assert_eq!(preserved[0].index, MSR_IA32_TSC_ADJUST);
    assert_eq!(preserved[0].data, 42);
    assert_eq!(msr_value(&msrs, MSR_IA32_TSC), Some(1_000_000));
    assert_eq!(msr_value(&msrs, 0xffff), None);
}

#[test]
fn unsupported_device_attr_matches_only_enxio_and_enotty() {
    assert!(is_unsupported_device_attr(libc::ENXIO));
    assert!(is_unsupported_device_attr(libc::ENOTTY));
    assert!(!is_unsupported_device_attr(libc::EINVAL));
    assert!(!is_unsupported_device_attr(libc::EFAULT));
    assert!(!is_unsupported_device_attr(libc::EPERM));
}

#[test]
fn live_kvm_multi_vcpu_tsc_offset_syncs_bit_identically() {
    let Ok(kvm) = Kvm::new() else {
        return;
    };
    let vm = kvm.create_vm().expect("create VM");
    let vcpus: Vec<VcpuFd> = (0_u64..8)
        .map(|id| vm.create_vcpu(id).expect("create vCPU"))
        .collect();

    let msr0 = Msrs::from_entries(&[kvm_msr_entry {
        index: MSR_IA32_TSC,
        reserved: 0,
        data: 123_456_789_000,
    }])
    .expect("msr table");
    assert_eq!(vcpus[0].set_msrs(&msr0).expect("set vCPU 0 TSC"), 1);

    let Some(reference_offset) = read_tsc_offset(&vcpus[0]).expect("read vCPU 0 offset") else {
        return;
    };

    for vcpu in &vcpus[1..] {
        // Delay between secondary vCPUs to prove immunity to host wall-clock elapsed time.
        std::thread::sleep(Duration::from_millis(1));
        assert!(write_tsc_offset(vcpu, reference_offset).expect("write offset"));
    }

    for (index, vcpu) in vcpus.iter().enumerate() {
        let actual = read_tsc_offset(vcpu)
            .expect("read synced offset")
            .expect("offset supported");
        assert_eq!(
            actual, reference_offset,
            "vCPU {index} tsc_offset drifted from vCPU 0"
        );
    }
}

#[test]
fn live_kvm_sync_boot_vcpus_aligns_all_offsets() {
    let Ok(kvm) = Kvm::new() else {
        return;
    };
    let vm = kvm.create_vm().expect("create VM");
    let vcpus: Vec<VcpuFd> = (0_u64..4)
        .map(|id| vm.create_vcpu(id).expect("create vCPU"))
        .collect();

    sync_boot_vcpus(&vcpus).expect("sync boot vCPUs");
    let Some(expected) = read_tsc_offset(&vcpus[0]).expect("read vCPU 0 offset") else {
        return;
    };
    for (index, vcpu) in vcpus.iter().enumerate() {
        let actual = read_tsc_offset(vcpu)
            .expect("read synced offset")
            .expect("offset supported");
        assert_eq!(actual, expected, "boot vCPU {index} tsc_offset drifted");
    }
}
