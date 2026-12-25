//! The `x86_64` machine: one KVM VM, one memory slot, one protected-mode vCPU, bounded devices.
//!
//! This module owns the machine-contract floor on a real `/dev/kvm`: memory registration, the
//! in-kernel interrupt controller, bootstrap register state, port I/O dispatch to a diagnostic
//! 16550 model, MMIO dispatch to the seven fixed virtio transports, queue-notify ioeventfds,
//! per-slot irqfds, one bounded device thread, deadline enforcement, and ordered cleanup. It
//! proves a raw halt guest, a PVH cold boot to a challenge-bound serial sentinel, and the
//! test-only sandbox machine that boots a compiled Generation for an authenticated guest
//! agent. It makes no readiness, snapshot, isolation, or latency claim on its own.

pub(crate) mod boot_info;
mod channel;
use crate::cmdline;
mod console_tap;
mod cpuid;
mod devices;
mod elf;
mod error;
mod event_loop;
mod events;
mod exits;
mod guest;
mod halt;
mod hypervisor;
mod kernel;
mod kick;
mod launch_page;
mod layout;
mod loader;
mod memory;
mod mmio;
mod ports;
mod run;
mod sandbox;
mod serial;
mod snapshot;
mod timing;
mod tsc;
mod vcpu;
mod watchdog;

/// Keeps the watchdog signal installed until this dedicated VMM process exits.
///
/// Call after entering a steady-state filter that forbids changing signal handlers.
/// The launch must have already installed the handler.
pub fn retain_watchdog_handler_until_process_exit() {
    watchdog::retain_process_handler();
}

use kvm_bindings::{KVM_PIT_SPEAKER_DUMMY, kvm_pit_config};
use kvm_ioctls::{Kvm, VcpuFd, VmFd};

pub use crate::cmdline::{BootNonce, compose_generation as generation_command_line};

pub use self::{
    channel::{ChannelError, ControlChannel},
    devices::{BLOCK_SIZE, DeviceIdentity, SandboxDisks},
    elf::ElfError,
    error::{MachineError, MachineErrorKind, Phase},
    event_loop::{EventLoopReport, SlotActivity},
    exits::{ExitCounts, ExitReason},
    guest::EXPECTED_SERIAL,
    halt::{HaltGuestConfig, HaltGuestEvidence, InterruptController, run_halt_guest},
    hypervisor::Hypervisor,
    kernel::{BootKernelConfig, KernelBootEvidence, KernelBootFailure, run_kernel_boot},
    launch_page::{LAUNCH_PAGE_GPA, LAUNCH_PAGE_SIZE, LAUNCH_PAGE_SLOT},
    memory::{HotplugBacking, HotplugRam, SharedRam},
    mmio::MmioCounters,
    ports::BusCounters,
    run::{GuestEnd, GuestExit},
    sandbox::{
        Milestone, MilestoneMark, NetworkAttachment, SandboxConfig, SandboxEvidence, SandboxMachine,
    },
    serial::SerialCounters,
    snapshot::{
        Artifact, ArtifactEvidence, CaptureExpectation, CaptureOutcome, CapturePoint,
        CaptureRequest, CheckpointError, CheckpointRequest, CheckpointTargets, PreparedCheckpoint,
        ResidentRestoreRequest, RestoreFacts, RestoreRequest, Restored, SnapshotError,
        SnapshotObjects, SnapshotPaths, Sterile, SterileRequest, SuspendAdmission, VerifiedCapture,
        attest_all, attest_sealed, capture, capture_checkpoint, check_checkpoint_cpu,
        inspect_capture_artifacts, prepare_checkpoint, prepare_fork, restore, restore_sterile,
    },
    timing::PhaseTiming,
};
use self::{layout::GuestLayout, memory::GuestRam, timing::Stopwatch};

/// Owned KVM resources in the order they must be released: VM, then KVM, then guest memory.
struct Machine {
    vm: VmFd,
    kvm: Kvm,
    ram: GuestRam,
}

impl Machine {
    /// Opens KVM, probes the capability contract, creates the VM, and registers guest RAM.
    fn create(ram_bytes: u64, clock: &mut Stopwatch) -> Result<Self, MachineError> {
        Self::create_with_huge_pages(ram_bytes, false, clock)
    }

    /// Opens KVM, creates the VM, and registers guest RAM with opt-in transparent hugepages.
    fn create_with_huge_pages(
        ram_bytes: u64,
        huge_pages: bool,
        clock: &mut Stopwatch,
    ) -> Result<Self, MachineError> {
        let kvm = Kvm::new().map_err(|error| MachineError::os(Phase::Open, error))?;
        clock.lap(Phase::Open);
        super::probe()
            .map_err(|error| MachineError::new(Phase::Probe, MachineErrorKind::Probe(error)))?;
        clock.lap(Phase::Probe);
        let layout = GuestLayout::new(ram_bytes)?;
        let vm = kvm
            .create_vm()
            .map_err(|error| MachineError::os(Phase::CreateVm, error))?;
        clock.lap(Phase::CreateVm);
        let ram = GuestRam::map_with_huge_pages(layout, huge_pages)?;
        clock.lap(Phase::MapMemory);
        ram.register(&vm)?;
        clock.lap(Phase::RegisterMemory);
        Ok(Self { vm, kvm, ram })
    }

    /// Takes ownership of resources another constructor produced, in release order.
    const fn adopt(kvm: Kvm, vm: VmFd, ram: GuestRam) -> Self {
        Self { vm, kvm, ram }
    }

    const fn vm_fd(&self) -> &VmFd {
        &self.vm
    }

    const fn kvm_fd(&self) -> &Kvm {
        &self.kvm
    }

    fn shared_ram(&self) -> memory::SharedRam {
        self.ram.shared()
    }

    /// Registers guest RAM at exactly the layout the snapshot certified.
    ///
    /// The machine derives its own range list from the certified RAM size, so a snapshot whose
    /// slot list disagrees with that derivation in count, order, address, object offset, size,
    /// or slot number is a machine this implementation cannot reproduce and is refused before
    /// any slot is published.
    fn register_certified_slots(
        &self,
        state: &crate::snapshot::kvm_state::VmState,
    ) -> Result<(), MachineError> {
        let certified = state.slots();
        let layout = self.ram.layout();
        let regions = layout.regions();
        let agrees = certified.len() == regions.len()
            && certified.iter().zip(regions).all(|(slot, region)| {
                slot.slot == region.slot
                    && slot.guest_address == region.guest_start
                    && slot.memory_offset == region.host_offset
                    && slot.size == region.size
            });
        if !agrees {
            return Err(MachineError::invalid(
                Phase::Restore,
                "the certified memory-slot layout is not the layout this machine derived",
            ));
        }
        self.ram.register(&self.vm)
    }

    /// Recreates the TSS window, the in-kernel interrupt controller, the timer, and the
    /// SOMA-owned interrupt routes, in the order KVM requires before any vCPU exists.
    fn recreate_platform(
        &self,
        state: &crate::snapshot::kvm_state::VmState,
        routing: &crate::snapshot::kvm_state::IrqRoutingState,
    ) -> Result<(), snapshot::SnapshotError> {
        let tss = usize::try_from(state.tss_address())
            .map_err(|_| MachineError::invalid(Phase::Restore, "TSS address overflow"))?;
        self.vm
            .set_tss_address(tss)
            .map_err(|error| MachineError::os(Phase::Restore, error))?;
        self.vm
            .create_irq_chip()
            .map_err(|error| MachineError::os(Phase::Restore, error))?;
        let config = kvm_pit_config {
            flags: KVM_PIT_SPEAKER_DUMMY,
            ..kvm_pit_config::default()
        };
        self.vm
            .create_pit2(config)
            .map_err(|error| MachineError::os(Phase::Restore, error))?;
        snapshot::write_routing(&self.vm, routing)
    }

    /// Sets the TSS window and optionally creates the in-kernel interrupt controller and PIT.
    fn configure_platform(
        &self,
        interrupt_controller: InterruptController,
        pit: bool,
        clock: &mut Stopwatch,
    ) -> Result<(), MachineError> {
        let tss = usize::try_from(layout::TSS_ADDRESS)
            .map_err(|_| MachineError::invalid(Phase::TssAddress, "TSS address overflow"))?;
        self.vm
            .set_tss_address(tss)
            .map_err(|error| MachineError::os(Phase::TssAddress, error))?;
        clock.lap(Phase::TssAddress);
        if interrupt_controller == InterruptController::InKernel {
            self.vm
                .create_irq_chip()
                .map_err(|error| MachineError::os(Phase::IrqChip, error))?;
            clock.lap(Phase::IrqChip);
        }
        if pit {
            if interrupt_controller != InterruptController::InKernel {
                return Err(MachineError::invalid(
                    Phase::Pit,
                    "the in-kernel PIT requires the in-kernel interrupt controller",
                ));
            }
            let config = kvm_pit_config {
                flags: KVM_PIT_SPEAKER_DUMMY,
                ..kvm_pit_config::default()
            };
            self.vm
                .create_pit2(config)
                .map_err(|error| MachineError::os(Phase::Pit, error))?;
            clock.lap(Phase::Pit);
        }
        Ok(())
    }

    /// Creates vCPU 0 with the filtered CPUID template and the contract's protected-mode state.
    fn boot_vcpu(&self, entry: u64, clock: &mut Stopwatch) -> Result<VcpuFd, MachineError> {
        let mut vcpus = self.boot_vcpus(entry, 1, cpuid::GuestMachine::one(), clock)?;
        vcpus
            .pop()
            .ok_or_else(|| MachineError::invalid(Phase::CreateVcpu, "no vCPU was created"))
    }

    /// Creates vCPUs `0..count`, installing the filtered CPUID template on each.
    ///
    /// The bootstrap processor takes the contract's protected-mode entry state; every other
    /// processor is left waiting for the INIT/SIPI the guest's own SMP bringup sends, which is
    /// where a real application processor starts. One dedicated host thread runs each of them,
    /// which is the machine contract's one-thread-per-vCPU property.
    ///
    /// What each vCPU's template states is the machine being booted, so a caller that boots a
    /// version 2 machine passes its contract and its processor count; a diagnostic boot is the
    /// single-processor version 1 machine and states nothing a host did not.
    fn boot_vcpus(
        &self,
        entry: u64,
        count: u16,
        machine: cpuid::GuestMachine,
        clock: &mut Stopwatch,
    ) -> Result<Vec<VcpuFd>, MachineError> {
        if count == 0 {
            return Err(MachineError::invalid(
                Phase::CreateVcpu,
                "a machine needs at least one vCPU",
            ));
        }
        let mut vcpus = Vec::with_capacity(usize::from(count));
        for index in 0..count {
            let vcpu = self
                .vm
                .create_vcpu(u64::from(index))
                .map_err(|error| MachineError::os(Phase::CreateVcpu, error))?;
            clock.lap(Phase::CreateVcpu);
            vcpus.push(vcpu);
        }
        for (index, vcpu) in vcpus.iter().enumerate() {
            cpuid::install(
                &self.kvm,
                vcpu,
                u8::try_from(index).map_err(|_| {
                    MachineError::invalid(
                        Phase::Cpuid,
                        "the vCPU index does not fit the APIC identifier field",
                    )
                })?,
                machine,
            )?;
            clock.lap(Phase::Cpuid);
        }
        tsc::sync_boot_vcpus(&vcpus)?;
        for (index, vcpu) in vcpus.iter().enumerate() {
            if index == 0 {
                vcpu::install_registers(vcpu, entry)?;
            } else {
                vcpu::install_ap_state(vcpu)?;
            }
            clock.lap(Phase::Regs);
        }
        Ok(vcpus)
    }
}
