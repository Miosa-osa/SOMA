//! Assembling a sandbox from restored state instead of from a cold boot.
//!
//! Everything after this point - the control channel, the fresh launch page, the repair
//! commit, the milestones, and the ordered teardown - is the same code the cold-boot proof
//! uses, so a restored Instance cannot take a weaker path to `Ready` than a booted one.

use std::sync::{Arc, Mutex, atomic::AtomicBool};

use kvm_ioctls::VcpuFd;
use vmm_sys_util::eventfd::EventFd;

use super::{Prepared, SandboxMachine, Stage, Timeline};
use crate::head_reads::HeadReadsHandle;
use crate::virtio::{FileBackend, MmioBus, VsockDevice};
use crate::x86_64::{
    Machine,
    devices::SharedBus,
    error::{MachineError, MachineErrorKind, Phase},
    events::{IrqLines, NotifyFds},
    launch_page::LaunchPageSlot,
    timing::Stopwatch,
};

/// Every owned resource a restore produced, in the order the machine will release them.
pub(in crate::x86_64) struct RestoredParts {
    pub(in crate::x86_64) machine: Machine,
    pub(in crate::x86_64) bus: MmioBus,
    /// Every restored vCPU, in index order.
    pub(in crate::x86_64) vcpus: Vec<VcpuFd>,
    pub(in crate::x86_64) serial_line: EventFd,
    pub(in crate::x86_64) irq: IrqLines,
    pub(in crate::x86_64) notify: NotifyFds,
    pub(in crate::x86_64) launch_page: LaunchPageSlot,
    pub(in crate::x86_64) clock: Stopwatch,
    pub(in crate::x86_64) timeline: Timeline,
    /// The exact command line the captured Generation was booted with.
    pub(in crate::x86_64) cmdline: String,
}

/// The frame path and address identity of one assigned network bundle.
///
/// A bundle is per-Instance authority, so a prepared worker cannot hold one and its network
/// device is built without a frame path. This is what arrives when the worker is claimed.
///
/// The descriptor must already be non-blocking: the device thread reads it inline, so a blocking
/// descriptor would stall every other device on the bus.
pub struct NetworkAttachment {
    /// The prepared TAP descriptor from the assigned bundle.
    pub tap: std::fs::File,
    /// The MAC the bundle leased for this Instance.
    pub mac: [u8; 6],
    /// Whether the TAP descriptor was opened with `IFF_VNET_HDR` and carries a 12-byte
    /// `virtio_net_hdr_v1` prefix on every read and write.
    pub vnet_hdr: bool,
}

impl SandboxMachine {
    /// Gives a machine built without them the private disk head, the durable volume, and the
    /// context identifier.
    ///
    /// A prepared worker is restored before any Instance exists, so it is built against a
    /// declared overlay shape, a declared volume shape, and the identifier the snapshot was
    /// captured holding. All three are per-Instance authority the prepared worker protocol
    /// transfers when the worker is claimed, and this is where that transfer lands in the
    /// machine. The volume's file is the one resource that must arrive here: a durable volume is
    /// built on a placeholder, and a machine that ran without this swap would give the guest an
    /// empty disk where its data belongs, so a declared volume with no file is refused.
    ///
    /// It is safe to do this to an already restored device because the vCPU has not been started:
    /// nothing in the guest has read the identifier or touched either disk since the restore, so
    /// no substitution can be observed as a change.
    ///
    /// # Errors
    ///
    /// Fails when a disk does not have the shape the device was built for, when the volume slot
    /// and the assigned file disagree, or when the identifier is not one a guest may hold.
    #[allow(
        clippy::too_many_arguments,
        reason = "per-Instance resource handoff at worker assignment"
    )]
    pub(in crate::x86_64) fn assign_instance_resources(
        &self,
        overlay: Option<std::fs::File>,
        volume: Option<std::fs::File>,
        guest_cid: u32,
        network: Option<NetworkAttachment>,
        reads: Option<HeadReadsHandle>,
        ephemeral_writeback: bool,
    ) -> Result<(), MachineError> {
        // Validate every fallible identity input before replacing either detached resource.
        // Once this succeeds, `set_guest_cid` cannot reject the same value while the bus lock is
        // held, so assignment cannot expose a half-updated device set.
        VsockDevice::validate_guest_cid(u64::from(guest_cid))
            .map_err(|error| MachineError::new(Phase::Devices, MachineErrorKind::Vsock(error)))?;
        // The head is the one device worth watching: it is a fresh inode whose pages are shared
        // with the Generation's template but not resident in it, so the guest's first read of it
        // faults every page in. Recording which ranges those were lets the next head for this
        // Generation be warmed while it is prepared rather than while the guest waits.
        let head = overlay
            .map(|overlay| {
                let backend = match &reads {
                    Some(reads) => {
                        FileBackend::recording(overlay, false, std::sync::Arc::clone(reads))
                    }
                    None => FileBackend::new(overlay, false),
                }?;
                Ok::<FileBackend, std::io::Error>(backend.with_no_flush(ephemeral_writeback))
            })
            .transpose()
            .map_err(|error| MachineError::io(Phase::Devices, &error))?;
        let data = volume
            .map(|volume| FileBackend::new(volume, false))
            .transpose()
            .map_err(|error| MachineError::io(Phase::Devices, &error))?;
        let mut bus = self.shared.lock();
        // A head for a machine with no overlay slot, or a slot with no head to fill it, is a
        // caller that thinks this is a different machine than it is; neither is resolved by
        // going ahead with whichever half was supplied.
        match (bus.overlay_mut(), head) {
            (Some(overlay), Some(head)) => {
                overlay
                    .device_mut()
                    .attach(Box::new(head))
                    .map_err(|error| {
                        MachineError::new(Phase::Devices, MachineErrorKind::Block(error))
                    })?;
            }
            (None, None) => {}
            _ => {
                return Err(MachineError::invalid(
                    Phase::Devices,
                    "the machine's overlay slot and the assigned head disagree",
                ));
            }
        }
        // Watching starts only once a head is bound, so a machine with no head neither records
        // nor reports anything.
        if let Some(reads) = reads {
            self.watch_head_reads(reads);
        }
        // At launch, bind the Instance's durable volume over the placeholder. A declared volume with no
        // file, or a file for a machine that has no volume slot, is a caller that thinks this is
        // a different machine than it is, and the guest must not be allowed to run on either.
        match (bus.volume_mut(), data) {
            (Some(volume), Some(data)) => {
                volume
                    .device_mut()
                    .attach(Box::new(data))
                    .map_err(|error| {
                        MachineError::new(Phase::Devices, MachineErrorKind::Block(error))
                    })?;
            }
            (None, None) => {}
            _ => {
                return Err(MachineError::invalid(
                    Phase::Devices,
                    "the machine's volume slot and the assigned volume disagree",
                ));
            }
        }
        bus.vsock_mut()
            .device_mut()
            .set_guest_cid(u64::from(guest_cid))
            .map_err(|error| MachineError::new(Phase::Devices, MachineErrorKind::Vsock(error)))?;
        // Attaching the frame path cannot fail, so it runs after every fallible step and keeps
        // the invariant above: no partly assigned device set is ever observable.
        //
        // An Instance without an admitted bundle keeps the device it was built with, which drops
        // every frame while the link is down. That is a machine with no network rather than one
        // whose network failed, and the two must not look alike.
        drop(bus);
        if let Some(network) = network {
            self.attach_network(network);
        }
        Ok(())
    }

    /// Wraps restored resources in the same machine the cold-boot path produces.
    ///
    /// # Errors
    ///
    /// Fails only when the host-work eventfd cannot be created.
    pub(in crate::x86_64) fn from_restored(parts: RestoredParts) -> Result<Self, MachineError> {
        let host_work = EventFd::new(libc::EFD_NONBLOCK)
            .map_err(|error| MachineError::io(Phase::Restore, &error))?;
        Ok(Self {
            machine: parts.machine,
            shared: Arc::new(SharedBus::new(parts.bus)),
            host_work: Arc::new(host_work),
            finished: Arc::new(AtomicBool::new(false)),
            launch_page: Mutex::new(Some(parts.launch_page)),
            console: None,
            ports: None,
            exits: Arc::new(crate::x86_64::exits::ExitLedger::new()),
            stage: Stage::Prepared(Prepared {
                vcpus: parts.vcpus,
                serial_line: parts.serial_line,
                irq: parts.irq,
                notify: parts.notify,
                restored: true,
            })
            .into(),
            clock: parts.clock,
            timeline: Mutex::new(parts.timeline),
            head_reads: Mutex::new(None),
            cmdline: parts.cmdline,
            entry: 0,
            initramfs: None,
            // A restore is not a capture: its volume arrives with the head and is assigned over
            // the placeholder before the guest runs.
            capture: false,
        })
    }
}
