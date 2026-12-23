use super::{Sections, TSS_ADDRESS};
use crate::snapshot::{
    compatibility::Incompatibility,
    device_state::{DeviceKind, tests::sample as sample_device},
    kvm_state::{
        IrqRoutingState, KvmStateError, MemorySlot, MsrEntries, MsrEntry, NestedState, PitState,
        VcpuState, VcpuStateParts, VmState,
        fixtures::{sample_clock, sample_irqchip, sample_routing, sample_vcpu},
    },
    manifest::{Manifest, tests::sample_header},
    section::{Section, SectionRole},
};
use crate::virtio::DeviceSet;
use crate::x86_64::snapshot::SnapshotError;

/// What capture writes: the contract's TSS window, no identity map, no routes, no nested state.
struct Platform {
    tss: u64,
    identity_map: u64,
    routing: IrqRoutingState,
    vcpu: VcpuState,
}

impl Platform {
    fn certified() -> Self {
        Self {
            tss: TSS_ADDRESS,
            identity_map: 0,
            routing: IrqRoutingState::default(),
            vcpu: sample_vcpu(None),
        }
    }

    fn read(self) -> Result<Sections, SnapshotError> {
        let section = |role, payload| Section::new(role, payload).unwrap();
        let slots = vec![MemorySlot {
            slot: 0,
            guest_address: 0,
            size: 0xa_0000,
            memory_offset: 0,
        }];
        let vm = VmState::new(slots, self.tss, self.identity_map).unwrap();
        let mut sections = vec![
            section(SectionRole::VmState, vm.encode()),
            section(SectionRole::Vcpu0, self.vcpu.encode()),
            section(SectionRole::Irqchip, sample_irqchip().encode()),
            section(SectionRole::IrqRouting, self.routing.encode()),
            section(SectionRole::KvmClock, sample_clock().encode()),
            section(SectionRole::Pit, PitState::default().encode()),
        ];
        let roles = [
            SectionRole::Device0,
            SectionRole::Device1,
            SectionRole::Device2,
            SectionRole::Device3,
            SectionRole::Device4,
        ];
        for (kind, role) in DeviceKind::ALL.into_iter().zip(roles) {
            sections.push(section(role, sample_device(kind).encode()));
        }
        sections.push(section(
            SectionRole::RepairPointMarker,
            b"repair-point-v1".to_vec(),
        ));
        let manifest = Manifest::new(sample_header(), sections).unwrap();
        Sections::read(manifest.state(), DeviceSet::FULL, 1)
    }
}

fn with_msr(index: u32) -> VcpuState {
    let state = sample_vcpu(None);
    VcpuState::new(VcpuStateParts {
        cpuid: state.cpuid().clone(),
        msrs: MsrEntries::new(vec![MsrEntry { index, value: 1 }]).unwrap(),
        regs: *state.regs(),
        sregs: *state.sregs(),
        fpu: *state.fpu(),
        xcrs: state.xcrs().clone(),
        xsave: state.xsave().clone(),
        lapic: state.lapic().clone(),
        mp_state: state.mp_state(),
        events: *state.events(),
        nested: None,
    })
    .unwrap()
}

#[test]
fn a_section_restore_would_install_or_drop_outside_the_contract_is_refused() {
    let certified = Platform::certified().read().unwrap();
    assert_eq!(certified.cpu_template, sample_header().cpu_template);
    let refused = |platform: Platform| platform.read().err();
    assert_eq!(
        refused(Platform {
            tss: 0x10_0000,
            ..Platform::certified()
        }),
        Some(SnapshotError::Incompatible(
            Incompatibility::MalformedVmState(KvmStateError::InvalidField {
                field: "tss_address",
                value: 0x10_0000,
            })
        ))
    );
    assert_eq!(
        refused(Platform {
            identity_map: 0xfffb_c000,
            ..Platform::certified()
        }),
        Some(SnapshotError::Incompatible(
            Incompatibility::MalformedVmState(KvmStateError::InvalidField {
                field: "identity_map_address",
                value: 0xfffb_c000,
            })
        ))
    );
    assert!(matches!(
        refused(Platform {
            routing: sample_routing(),
            ..Platform::certified()
        }),
        Some(SnapshotError::KvmState(KvmStateError::TooManyEntries {
            count: 5,
            ..
        }))
    ));
    assert_eq!(
        refused(Platform {
            vcpu: sample_vcpu(Some(NestedState::Svm {
                flags: 1,
                vmcb_pa: 0x1000,
                vmcb12: Box::new([0; crate::snapshot::kvm_state::NESTED_BLOB_LEN]),
            })),
            ..Platform::certified()
        }),
        Some(SnapshotError::NestedStatePresent)
    );
    // IA32_FEATURE_CONTROL: host-writable, and not a register a snapshot may carry.
    assert!(matches!(
        refused(Platform {
            vcpu: with_msr(0x3a),
            ..Platform::certified()
        }),
        Some(SnapshotError::KvmState(KvmStateError::InvalidField {
            value: 0x3a,
            ..
        }))
    ));
}
