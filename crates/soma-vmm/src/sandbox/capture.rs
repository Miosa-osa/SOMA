//! Booting the source machine of a Generation and writing its snapshot.
//!
//! The source machine gets no launch page, so it reaches the repair point with no Instance
//! identity, no session, and no key anywhere in guest memory. That is what makes the captured
//! objects safe to share across every Instance restored from them.
//!
//! The jailed worker and the capture tool of a host that jails nothing both run this, so a
//! Generation does not depend on where it was captured. It opens nothing and names nothing.

use std::fs::File;
use std::io::Write as _;
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::time::{Duration, Instant};

use soma_kvm::memory_layout::{GuestLayout, HotplugRegion};
use soma_kvm::x86_64::{
    CapturePoint, CaptureRequest, CaptureTargets, DeviceIdentity, Hypervisor, SandboxConfig,
    SandboxDisks, SandboxMachine, SnapshotFiles, capture,
};
use soma_kvm::{DeviceSet, MachineContract};

use super::identity::GUEST_MAC;
use crate::Generation;

/// The console line the pinned agent prints when it parks awaiting launch material.
const REPAIR_POINT_LINE: &[u8] = b"soma-guest-agent: awaiting launch material";
/// The context identifier the source machine holds; every restore is given a fresh one.
const CAPTURE_CID: u32 = 3;
/// How long the source machine has to announce its repair point.
pub const CAPTURE_DEADLINE: Duration = Duration::from_secs(120);
/// How long each vCPU has to leave `KVM_RUN`, before the capture and again at the end.
const PAUSE_GRACE: Duration = Duration::from_secs(10);

/// The files the source machine is built from.
pub struct SourceDisks {
    pub kernel: File,
    pub initramfs: File,
    pub root: File,
    /// A writable copy of the overlay template, for a Generation with writable storage.
    pub overlay: Option<File>,
    /// The empty placeholder of a Generation that declares a volume.
    pub volume: Option<File>,
}

/// The files one capture writes; memory and overlay are as [`SnapshotFiles`] asks for them.
pub struct SourceOutputs {
    pub state: File,
    pub memory: File,
    /// Takes the guest's console, also of a capture that failed.
    pub console: File,
    pub overlay: Option<File>,
}

impl SourceOutputs {
    /// The descriptors a capture request carries, in the order [`Self::from_descriptors`] takes.
    #[must_use]
    pub fn descriptors(&self) -> Vec<BorrowedFd<'_>> {
        [&self.state, &self.memory, &self.console]
            .into_iter()
            .chain(&self.overlay)
            .map(File::as_fd)
            .collect()
    }

    /// Takes the descriptors of one capture request, or `None` when their number is wrong.
    #[must_use]
    pub fn from_descriptors(generation: &Generation, descriptors: Vec<OwnedFd>) -> Option<Self> {
        if descriptors.len() != 3 + usize::from(generation.devices().writable_disk()) {
            return None;
        }
        let mut files = descriptors.into_iter().map(File::from);
        Some(Self {
            state: files.next()?,
            memory: files.next()?,
            console: files.next()?,
            overlay: files.next(),
        })
    }
}

/// Boots the source machine of `generation` and writes its snapshot into `outputs`.
///
/// The machine is gone when this returns.
///
/// # Errors
///
/// Returns why nothing usable was written, for a person to read.
pub fn capture_source(
    hypervisor: Hypervisor,
    generation: &Generation,
    disks: SourceDisks,
    outputs: SourceOutputs,
) -> Result<(), String> {
    let mut root = duplicate(&disks.root)?;
    let mut head = disks.overlay.as_ref().map(duplicate).transpose()?;
    let config = config(generation, disks)?;
    let contract = config.contract;
    let SourceOutputs {
        state,
        memory,
        mut console,
        overlay,
    } = outputs;
    if overlay.is_some() != head.is_some() {
        return Err("the files to write do not match the Generation's disks".to_owned());
    }

    let mut sandbox = SandboxMachine::create_on(hypervisor, config)
        .map_err(|error| format!("create: {error}"))?;
    sandbox.watch_console(REPAIR_POINT_LINE);
    sandbox.start().map_err(|error| format!("start: {error}"))?;
    let captured = capture(
        &mut sandbox,
        CaptureRequest {
            targets: CaptureTargets::Files(SnapshotFiles::new(memory, overlay, state)),
            candidate_id: *generation.id().as_bytes(),
            root: &mut root,
            overlay: head.as_mut(),
            repair_point_line: REPAIR_POINT_LINE.to_vec(),
            point: CapturePoint::ConsoleLine,
            grace: PAUSE_GRACE,
            contract,
        },
        Instant::now() + CAPTURE_DEADLINE,
    );
    let evidence = sandbox.finish(PAUSE_GRACE);
    let written = console.write_all(&evidence.serial);
    captured.map_err(|error| format!("capture: {error}"))?;
    written.map_err(|error| format!("keep the console: {error}"))
}

fn duplicate(file: &File) -> Result<File, String> {
    file.try_clone()
        .map_err(|error| format!("duplicate a disk: {error}"))
}

/// The machine `generation` declares, over disks that must be the ones it declares.
fn config(generation: &Generation, disks: SourceDisks) -> Result<SandboxConfig, String> {
    let (machine, declared) = (generation.machine(), generation.devices());
    let capacity = declared.volume_capacity().map(std::num::NonZeroU64::get);
    let length = |file: &File| file.metadata().map(|metadata| metadata.len()).ok();
    if disks.overlay.is_some() != declared.writable_disk()
        || disks.volume.as_ref().and_then(length) != capacity
        || (declared.extra_volumes() > 0 && capacity.is_none())
    {
        return Err("the disks are not the ones the Generation declares".to_owned());
    }
    let contract = MachineContract::require(machine.contract().get())
        .map_err(|error| format!("a machine contract this build does not have: {error:?}"))?;
    let ram_bytes = machine.memory().get();
    // Placed from the size alone, so every launch of the Generation puts it at the same address.
    let hotplug = machine
        .hotplug()
        .map(|bytes| {
            let layout = GuestLayout::new(ram_bytes)
                .map_err(|error| format!("the memory layout: {error:?}"))?;
            HotplugRegion::new(layout, bytes.get())
                .map_err(|error| format!("the resizable memory region: {error:?}"))
        })
        .transpose()?;
    Ok(SandboxConfig {
        kernel: disks.kernel,
        initramfs: disks.initramfs,
        disks: SandboxDisks {
            root: disks.root,
            overlay: disks.overlay,
            volume: disks.volume,
            volume_placeholder: true,
        },
        identity: DeviceIdentity {
            guest_cid: CAPTURE_CID,
            guest_mac: GUEST_MAC,
        },
        ram_bytes,
        vcpus: machine.vcpus().get(),
        contract,
        devices: DeviceSet::new(declared.writable_disk(), declared.network())
            .with_mem(hotplug.is_some())
            .with_volume(capacity.is_some())
            .with_extra_volumes(declared.extra_volumes()),
        hotplug,
        ephemeral_writeback: false,
        huge_pages: false,
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::*;
    use crate::{
        ContractVersion, DeclaredDevices, DiskBytes, GenerationId, HotplugBytes, MachineSpec,
        MemoryBytes, VcpuCount,
    };

    fn generation(devices: DeclaredDevices) -> Generation {
        let machine = MachineSpec::new(
            VcpuCount::new(2).expect("vcpus"),
            MemoryBytes::new(1 << 30).expect("memory"),
            DiskBytes::new(1 << 20).expect("disk"),
        )
        .with_contract(ContractVersion::new(3).expect("contract"))
        .with_hotplug(HotplugBytes::new(1 << 30).expect("hotplug"));
        Generation::new(
            GenerationId::new([7; 32]).expect("generation"),
            machine,
            devices,
        )
    }

    fn file(length: u64) -> File {
        let file = tempfile::tempfile().expect("file");
        file.set_len(length).expect("length");
        file
    }

    fn disks(volume: Option<u64>) -> SourceDisks {
        SourceDisks {
            kernel: file(1),
            initramfs: file(1),
            root: file(4096),
            overlay: Some(file(4096)),
            volume: volume.map(file),
        }
    }

    #[test]
    fn the_source_machine_is_the_one_the_generation_declares() {
        let declared = DeclaredDevices::new(true, true)
            .with_volume_capacity(NonZeroU64::new(8192).expect("capacity"))
            .with_extra_volumes(4);
        let config = config(&generation(declared), disks(Some(8192))).expect("a machine");
        assert_eq!((config.vcpus, config.ram_bytes), (2, 1 << 30));
        assert_eq!(config.contract.version(), 3);
        assert!(config.devices.mem() && config.devices.volume() && config.devices.net());
        assert_eq!(config.devices.extra_volumes(), 4);
        assert_eq!(config.hotplug.map(|region| region.size), Some(1 << 30));
        assert!(config.disks.volume_placeholder, "no tenant's volume");

        let without_vdc = DeclaredDevices::new(true, true).with_extra_volumes(2);
        assert!(super::config(&generation(without_vdc), disks(None)).is_err());
    }

    #[test]
    fn a_request_brings_exactly_the_files_its_generation_needs() {
        let descriptors = |count| (0..count).map(|_| OwnedFd::from(file(0))).collect();
        let with_head = generation(DeclaredDevices::new(true, false));
        let without = generation(DeclaredDevices::new(false, false));
        for (generation, needed) in [(&with_head, 4), (&without, 3)] {
            let taken = |count| SourceOutputs::from_descriptors(generation, descriptors(count));
            let outputs = taken(needed).expect("the files");
            assert_eq!(outputs.overlay.is_some(), needed == 4);
            assert!(taken(needed - 1).is_none() && taken(needed + 1).is_none());
        }
    }

    #[test]
    fn disks_the_generation_does_not_declare_are_refused() {
        let with_volume = DeclaredDevices::new(true, false)
            .with_volume_capacity(NonZeroU64::new(8192).expect("capacity"));
        assert!(config(&generation(with_volume), disks(None)).is_err());
        assert!(config(&generation(with_volume), disks(Some(4096))).is_err());
        let plain = DeclaredDevices::new(true, false);
        assert!(config(&generation(plain), disks(Some(8192))).is_err());
        let diskless = DeclaredDevices::new(false, false);
        assert!(config(&generation(diskless), disks(None)).is_err());
    }
}
