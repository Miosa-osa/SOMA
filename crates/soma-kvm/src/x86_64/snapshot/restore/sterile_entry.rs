//! The sterile restore entry point, split out to hold its file inside the source budget.
#[allow(
    clippy::wildcard_imports,
    reason = "this module is its parent's body moved wholesale; naming every import would obscure it"
)]
use super::*;

/// Restores one machine that holds no Instance authority yet.
///
/// # Errors
///
/// Returns the first typed failure; every resource acquired before it is released in reverse
/// ownership order as the partially built machine unwinds.
pub fn restore_sterile(request: SterileRequest) -> Result<Sterile, SnapshotError> {
    let SterileRequest {
        mut objects,
        hypervisor,
        root,
        overlay_capacity_bytes,
        volume_capacity_bytes,
        devices,
        memory_bytes,
        vcpus,
        contract,
        verify_artifacts,
        hotplug,
        huge_pages,
    } = request;
    let timeline = Timeline::new();
    let kvm = open_kvm(hypervisor)?;
    let state_bytes = objects.state_bytes()?;
    let manifest = Manifest::decode(&state_bytes)?;
    let declared = devices::Declared {
        overlay_capacity_bytes,
        volume_capacity_bytes,
        set: devices,
        contract,
    };
    let state = validate_state(
        &kvm,
        manifest.state(),
        memory_bytes,
        vcpus,
        declared,
        hotplug,
    )?;
    let repair_point_line =
        marker::decode(section(manifest.state(), SectionRole::RepairPointMarker)?)?;
    if verify_artifacts {
        verify(&mut objects, &manifest, &state)?;
    }
    let facts = facts(
        manifest.state(),
        Digest::of(&state_bytes),
        repair_point_line,
        &state,
    )?;
    let (machine, sequence) = rebuild(
        kvm,
        root,
        objects.memory(),
        &state,
        &facts,
        declared,
        hotplug,
        huge_pages,
        timeline,
    )?;
    Ok(Sterile {
        machine,
        facts,
        sequence,
    })
}

pub(super) fn open_kvm(hypervisor: Hypervisor) -> Result<kvm_ioctls::Kvm, SnapshotError> {
    Ok(hypervisor
        .handle()
        .map_err(|error| MachineError::os(Phase::Restore, error))?)
}

pub(super) fn validate_state(
    kvm: &kvm_ioctls::Kvm,
    manifest: crate::snapshot::manifest::StateView<'_>,
    memory_bytes: u64,
    vcpus: u16,
    declared: devices::Declared,
    hotplug: Option<crate::memory_layout::HotplugRegion>,
) -> Result<Sections, SnapshotError> {
    let profile = profile::host_profile(kvm, memory_bytes, vcpus, declared.contract, declared.set)?;
    compatibility::check_state(&profile, manifest)?;
    compatibility::check_state_hotplug(hotplug, manifest)?;
    Sections::read(manifest, declared.set, vcpus)
}

pub(super) fn facts(
    manifest: crate::snapshot::manifest::StateView<'_>,
    snapshot: Digest,
    repair_point_line: Vec<u8>,
    state: &Sections,
) -> Result<SterileFacts, SnapshotError> {
    Ok(SterileFacts {
        snapshot,
        candidate_id: *manifest.header.candidate_id.as_bytes(),
        memory_bytes: manifest.header.memory.size(),
        repair_point_line,
        mac: net_mac(state.slot(Slot::Net))?,
        captured_cid: vsock_cid(state.slot(Slot::Vsock))?,
        vcpus: manifest.header.vcpu_count,
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "all inputs are validated by the format-specific entry point"
)]
pub(super) fn rebuild(
    kvm: kvm_ioctls::Kvm,
    root: std::fs::File,
    memory: &std::fs::File,
    state: &Sections,
    facts: &SterileFacts,
    declared: devices::Declared,
    hotplug: Option<crate::memory_layout::HotplugRegion>,
    huge_pages: bool,
    mut timeline: Timeline,
) -> Result<(SandboxMachine, RestoreSequence), SnapshotError> {
    let mut sequence = RestoreSequence::start();
    let devices = declared.set;
    let contract = declared.contract;
    sequence.complete(RestoreStep::ValidateManifest)?;
    timeline.mark(Milestone::ValidateManifest);

    let vm = kvm
        .create_vm()
        .map_err(|error| MachineError::os(Phase::Restore, error))?;
    sequence.complete(RestoreStep::CreateVm)?;
    timeline.mark(Milestone::CreateVm);

    let mut ram = guest_memory::map(memory, facts.memory_bytes, huge_pages, &mut timeline)?;
    // The region is never in the memory object, so it restores empty from its geometry alone.
    if let Some(region) = hotplug {
        ram.attach_hotplug_with_huge_pages(region, huge_pages)?;
    }
    sequence.complete(RestoreStep::MapMemoryPrivately)?;
    timeline.mark(Milestone::MapMemory);

    // The launch page is a separate slot the snapshot never contained, and it stays empty
    // until `write_launch_page` publishes the material just before the resume. It is added
    // while the VM still has no vCPU, because that is what a memory-slot addition costs; the
    // identical call after the vCPU exists costs two milliseconds. It is also bound before the
    // machine adopts the VM, so on any later failure the VM is released before this mapping
    // is, which is the ownership order `RamMapping` relies on.
    let launch_page = LaunchPageSlot::map_and_register(&vm)?;
    timeline.mark(Milestone::LaunchPageMapped);

    let machine = Machine::adopt(kvm, vm, ram);
    machine.register_certified_slots(&state.vm)?;
    sequence.complete(RestoreStep::RegisterMemorySlots)?;
    timeline.mark(Milestone::RegisterSlots);

    machine.recreate_platform(&state.vm, &state.routing)?;
    timeline.mark(Milestone::Platform);
    let bus = recreate_devices(
        &machine,
        root,
        state,
        &Identity {
            mac: facts.mac,
            captured_cid: facts.captured_cid,
        },
        declared,
    )?;
    sequence.complete(RestoreStep::RecreateIrqchipAndDevices)?;
    timeline.mark(Milestone::Devices);

    // One descriptor per certified processor, and each carries the section captured for that
    // index: a machine restored with the wrong processor's registers would come back believing
    // it is a different one. All vCPUs are created before configuring vCPU 0 so no later
    // `create_vcpu` resets KVM's matched-TSC tracker before secondary offsets are synchronized.
    let vcus = restore_vcpus(&machine, state, contract)?;
    sequence.complete(RestoreStep::CreateVcpu)?;
    timeline.mark(Milestone::Vcpu);
    sequence.complete(RestoreStep::RestoreCpuidAndMsrs)?;
    sequence.complete(RestoreStep::RestoreVcpuState)?;
    timeline.mark(Milestone::VcpuRestored);

    let serial_line = EventFd::new(libc::EFD_NONBLOCK)
        .map_err(|error| MachineError::io(Phase::Restore, &error))?;
    machine
        .vm_fd()
        .register_irqfd(&serial_line, SERIAL_GSI)
        .map_err(|error| MachineError::os(Phase::Restore, error))?;
    let mut irq = IrqLines::create(devices)?;
    irq.register(machine.vm_fd())?;
    let notify = NotifyFds::register(machine.vm_fd(), &bus)?;
    // Every route exists before any captured interrupt state is armed.
    platform::write_irqchip(machine.vm_fd(), &state.irqchip)?;
    platform::write_pit(machine.vm_fd(), state.pit)?;
    // Frozen: the paused clock, never realtime-advanced - see ClockState::frozen.
    platform::write_clock(machine.vm_fd(), state.clock.frozen())?;
    sequence.complete(RestoreStep::RestoreDeviceAndInterruptState)?;
    timeline.mark(Milestone::Events);

    let machine = SandboxMachine::from_restored(RestoredParts {
        machine,
        bus,
        vcpus: vcus,
        serial_line,
        irq,
        notify,
        launch_page,
        clock: Stopwatch::new(),
        timeline,
        cmdline: crate::cmdline::compose_generation_for(devices, contract),
    })?;
    Ok((machine, sequence))
}

fn restore_vcpus(
    machine: &Machine,
    state: &Sections,
    contract: crate::contract::MachineContract,
) -> Result<Vec<kvm_ioctls::VcpuFd>, SnapshotError> {
    use crate::x86_64::{cpuid::GuestMachine, tsc};

    let captured_vcpus = state.vcpus.as_slice();
    let count = u16::try_from(captured_vcpus.len())
        .map_err(|_| MachineError::invalid(Phase::Restore, "vCPU count overflow"))?;
    // The table each processor gets is derived from this host and matched to the header digest
    // compatibility accepted. The table inside a section is never installed.
    let cpuid = profile::CertifiedCpuid::select(
        machine.kvm_fd(),
        GuestMachine::new(contract, count),
        state.cpu_template,
    )?;
    let mut vcus = Vec::with_capacity(captured_vcpus.len());
    for index in 0..captured_vcpus.len() {
        let id = u64::try_from(index)
            .map_err(|_| MachineError::invalid(Phase::Restore, "vCPU index overflow"))?;
        let vcpu = machine
            .vm_fd()
            .create_vcpu(id)
            .map_err(|error| MachineError::os(Phase::Restore, error))?;
        vcus.push(vcpu);
    }
    let Some((first_vcpu, rest_vcpus)) = vcus.split_first() else {
        return Ok(vcus);
    };
    let first_state = &captured_vcpus[0];
    let first_template = cpuid.for_vcpu(0)?;
    vcpu::write_configuration(first_vcpu, &first_template, first_state)?;
    processor_number::write(first_vcpu, &first_template, 0)?;

    if !rest_vcpus.is_empty() {
        let vcpu0_tsc = tsc::msr_value(first_state.msrs(), tsc::MSR_IA32_TSC);
        let vcpu0_tsc_adjust = tsc::msr_value(first_state.msrs(), tsc::MSR_IA32_TSC_ADJUST);
        let reference_offset =
            tsc::read_tsc_offset(first_vcpu).map_err(|errno| SnapshotError::Ioctl {
                operation: "KVM_GET_DEVICE_ATTR",
                errno,
            })?;
        let mut fallback_tsc_sync = reference_offset.is_none();
        for (index, (vcpu, captured)) in rest_vcpus.iter().zip(&captured_vcpus[1..]).enumerate() {
            let template = cpuid.for_vcpu(index + 1)?;
            tsc::write_secondary_configuration(vcpu, &template, captured, vcpu0_tsc_adjust)?;
            processor_number::write(vcpu, &template, index + 1)?;
            if let Some(offset) = reference_offset {
                let applied =
                    tsc::write_tsc_offset(vcpu, offset).map_err(|errno| SnapshotError::Ioctl {
                        operation: "KVM_SET_DEVICE_ATTR",
                        errno,
                    })?;
                if !applied {
                    fallback_tsc_sync = true;
                }
            }
        }
        if fallback_tsc_sync && let Some(tsc0) = vcpu0_tsc {
            for vcpu in &vcus {
                tsc::write_tsc_msr(vcpu, tsc0)?;
            }
        }
    }

    for (vcpu, captured) in vcus.iter().zip(captured_vcpus) {
        vcpu::write_registers(machine.kvm_fd(), vcpu, captured)?;
    }
    Ok(vcus)
}
