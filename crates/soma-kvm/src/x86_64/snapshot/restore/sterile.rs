//! A restored machine that does not yet serve any Instance.
//!
//! A Launch pays for machine creation on the request path, and a prepared worker exists to have
//! paid it already. That requires a machine which can be built before the Instance it will serve,
//! which means building it without the two things that belong to that Instance: the private disk
//! head and the vsock context identifier.

use std::fs::File;

use super::{
    Cell, Digest, Hypervisor, NetworkAttachment, RestoreFacts, RestoreSequence, Restored,
    SandboxMachine, SnapshotError, SnapshotObjects, readiness,
};

/// What a prepared worker is restored from, before any Instance exists.
///
/// It names the immutable artifacts and the shape of the private head, and deliberately not the
/// head itself, the context identifier, or the launch page. Those are per-Instance authority
/// that the prepared worker protocol transfers when the worker is claimed, and a worker holding
/// any of them before then would not be sterile.
pub struct SterileRequest {
    /// The published snapshot, as the handles this machine reads it through.
    pub objects: SnapshotObjects,
    /// Where this machine's `/dev/kvm` handle comes from.
    pub hypervisor: Hypervisor,
    /// The immutable root, which every Instance of this Generation shares.
    pub root: File,
    /// The capacity the private head will have when one is attached, or `None` for a Generation
    /// that declared no writable storage and so will never be given one.
    pub overlay_capacity_bytes: Option<u64>,
    /// The capacity the durable volume device is declared with, or `None` for a Generation
    /// that declared no persistence and so has no volume slot at all.
    pub volume_capacity_bytes: Option<u64>,
    /// The optional devices this Generation declared.
    pub devices: crate::virtio::DeviceSet,
    /// Guest RAM the caller expects, from the Generation shape rather than from the snapshot.
    pub memory_bytes: u64,
    /// The vCPU count the Generation declared, from its shape rather than from the snapshot.
    pub vcpus: u16,
    /// The machine contract the Generation was built under; a snapshot of another is refused.
    pub contract: crate::contract::MachineContract,
    /// Whether to re-hash the memory object and the overlay template before mapping.
    pub verify_artifacts: bool,
    /// The hotplug region the Generation declared, or `None` for a machine without one.
    pub hotplug: Option<crate::memory_layout::HotplugRegion>,
    /// Opt-in transparent hugepages (`MADV_HUGEPAGE`) for guest RAM and hotplug memory.
    pub huge_pages: bool,
}

/// A restored machine that holds no per-Instance authority yet.
///
/// It has paid everything a restore costs except the last two steps, so a pool of these is what
/// lets a Launch skip machine creation entirely.
pub struct Sterile {
    pub(super) machine: SandboxMachine,
    pub(super) facts: SterileFacts,
    pub(super) sequence: RestoreSequence,
}

/// What the snapshot said this machine is, before an Instance is assigned to it.
pub(super) struct SterileFacts {
    pub(super) snapshot: Digest,
    pub(super) candidate_id: [u8; 32],
    pub(super) memory_bytes: u64,
    pub(super) repair_point_line: Vec<u8>,
    pub(super) mac: [u8; 6],
    pub(super) captured_cid: u64,
    pub(super) vcpus: u16,
}

impl Sterile {
    /// The backing over the restored machine's empty hotplug region, if the snapshot carried one.
    ///
    /// The memory device is rebuilt from this before the machine runs.
    #[must_use]
    pub fn hotplug_backing(&self) -> Option<crate::x86_64::HotplugBacking> {
        self.machine.hotplug_backing()
    }

    /// Consumes the sterile worker and gives the resulting restore fresh Instance authority.
    ///
    /// The readiness secret is sampled only after resource assignment succeeds.
    /// Any failure consumes and drops the machine instead of returning partial authority.
    ///
    /// # Errors
    ///
    /// Returns a typed failure for an invalid private head, an absent or misshapen durable
    /// volume, an invalid CID, or a readiness secret that cannot be sampled.
    pub fn assign(
        self,
        overlay: Option<File>,
        volume: Option<File>,
        guest_cid: u32,
        network: Option<NetworkAttachment>,
        reads: Option<crate::head_reads::HeadReadsHandle>,
    ) -> Result<Restored, SnapshotError> {
        self.assign_with_writeback(overlay, volume, guest_cid, network, reads, false)
    }

    /// Consumes the sterile worker with explicit opt-in writeback tuning for the private overlay.
    ///
    /// `ephemeral_writeback` applies only to the private overlay head and never to durable
    /// volumes or the immutable root.
    ///
    /// # Errors
    ///
    /// Returns a typed failure for an invalid private head, an absent or misshapen durable
    /// volume, an invalid CID, or a readiness secret that cannot be sampled.
    #[allow(
        clippy::too_many_arguments,
        reason = "per-Instance resource handoff matching Sterile::assign"
    )]
    pub fn assign_with_writeback(
        self,
        overlay: Option<File>,
        volume: Option<File>,
        guest_cid: u32,
        network: Option<NetworkAttachment>,
        reads: Option<crate::head_reads::HeadReadsHandle>,
        ephemeral_writeback: bool,
    ) -> Result<Restored, SnapshotError> {
        let Self {
            machine,
            facts,
            sequence,
        } = self;
        machine.assign_instance_resources(
            overlay,
            volume,
            guest_cid,
            network,
            reads,
            ephemeral_writeback,
        )?;
        let readiness = readiness::sample_challenge()?;
        Ok(Restored {
            machine,
            facts: RestoreFacts {
                snapshot: facts.snapshot,
                candidate_id: facts.candidate_id,
                memory_bytes: facts.memory_bytes,
                repair_point_line: facts.repair_point_line,
                mac: facts.mac,
                captured_cid: facts.captured_cid,
                guest_cid,
                vcpus: facts.vcpus,
            },
            sequence: Cell::new(sequence),
            readiness,
            spent: Cell::new(false),
            launch: Cell::new(None),
        })
    }
}
