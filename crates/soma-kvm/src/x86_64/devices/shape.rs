//! What the devices of one machine are made of, before any of them exists.
//!
//! The resources a caller has to open, the identity a caller has to assign, and the two
//! translations from the declared shape to the device models: a machine contract to the
//! transfer shape its block devices advertise, and a role plus a store to a built device.

use std::fs::File;

use super::super::error::{MachineError, MachineErrorKind, Phase};
use crate::contract::MachineContract;
use crate::virtio::{
    BLOCK_SERIAL_LEN, BlockDevice, BlockRole, EXTRA_VOLUME_SLOT_COUNT, FileBackend, NetOffloads,
    TransferShape,
};

/// Logical block size reported by block devices; equal to the EROFS and ext4 block size.
pub const BLOCK_SIZE: u32 = 4096;
pub(super) const ROOT_SERIAL: &[u8] = b"soma-root";
pub(super) const OVERLAY_SERIAL: &[u8] = b"soma-overlay";
pub(super) const VOLUME_SERIAL: &[u8] = b"soma-volume";
pub(super) const EXTRA_VOLUME_SERIALS: [&[u8]; EXTRA_VOLUME_SLOT_COUNT] =
    [b"soma-vol-0", b"soma-vol-1", b"soma-vol-2", b"soma-vol-3"];

/// The transfer shape the block devices of a machine contract advertise.
///
/// Version 1 has offered this device surface since it was certified and its digest is pinned to
/// it, so version 1 keeps advertising nothing and keeps its kernel's own defaults. Version 2 is
/// the shape a build workload runs in, and there the device states the largest request it
/// answers so the driver never forms one the parser has to reject.
#[must_use]
pub(crate) const fn block_transfer(contract: MachineContract) -> TransferShape {
    match contract {
        MachineContract::V1 => TransferShape::Undeclared,
        MachineContract::V2
        | MachineContract::V3
        | MachineContract::V4
        | MachineContract::V5
        | MachineContract::V6
        | MachineContract::V7 => TransferShape::Declared,
    }
}

/// The network offload profile a machine contract advertises.
///
/// Contracts V1 through V6 keep the legacy MAC-only surface and 256-entry rings so captured
/// snapshots restore onto the exact device surface they were taken from. Contract V7 enables
/// checksum, TSO4/TSO6, mergeable receive buffers, and 1024-entry rings.
#[must_use]
pub(crate) const fn net_offloads(contract: MachineContract) -> NetOffloads {
    match contract {
        MachineContract::V1
        | MachineContract::V2
        | MachineContract::V3
        | MachineContract::V4
        | MachineContract::V5
        | MachineContract::V6 => NetOffloads::Disabled,
        MachineContract::V7 => NetOffloads::Enabled,
    }
}

/// Preopened disk images: the immutable root must not be writable through this handle.
pub struct SandboxDisks {
    /// The EROFS Generation root, opened read-only.
    pub root: File,
    /// The Instance-private ext4 overlay head, opened read-write, when there is one.
    ///
    /// A Generation that declared no writable storage has none: the guest mounts the immutable
    /// root read-only and never composes an `OverlayFS`, so there is no head to clone and the
    /// largest and most variable cost on the launch path is not paid at all.
    pub overlay: Option<File>,
    /// The durable data volume of ADR 0053 Step A, opened read-write, when the Generation
    /// declares persistence.
    ///
    /// A capture attaches the scratch file the device is declared with, marked as the
    /// placeholder; a launch binds the Instance's own volume file and leaves this false, so the
    /// device serves that file from the first instruction and no snapshot carries tenant data.
    pub volume: Option<File>,
    /// Whether `volume` is the capture's placeholder rather than an Instance's own volume.
    ///
    /// A placeholder cannot be a zero-length file, because a block device with no capacity is
    /// refused when it is built. It is a file of the class the Generation declares whose device
    /// stands on it: the guest sees a disk with nothing on it, and the next attach binds the
    /// Instance's own file over it.
    pub volume_placeholder: bool,
}

/// Non-secret device identity assigned to one Instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// The guest vsock context identifier, at least 3.
    pub guest_cid: u32,
    /// The effective unicast MAC the guest will install; reported in virtio-net config.
    pub guest_mac: [u8; 6],
}

/// Pads a short name into the fixed-width serial field the guest reads for `GET_ID`.
pub(super) fn serial(name: &[u8]) -> [u8; BLOCK_SERIAL_LEN] {
    let mut serial = [0_u8; BLOCK_SERIAL_LEN];
    serial[..name.len()].copy_from_slice(name);
    serial
}

/// The capacity each optional block device is declared with, when it is declared at all.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DetachedCapacities {
    /// The private head's capacity, or `None` for a Generation with no writable storage.
    pub(crate) overlay: Option<u64>,
    /// The durable volume's capacity, or `None` for a Generation with no persistence.
    pub(crate) volume: Option<u64>,
}

/// Refuses a mismatch between the declared device set and the supplied overlay file or capacity.
pub(super) fn overlay_disagreement() -> MachineError {
    MachineError::invalid(Phase::Devices, "the device set and the overlay disagree")
}

/// Refuses a mismatch between the declared device set and the supplied volume file or capacity.
pub(super) fn volume_disagreement() -> MachineError {
    MachineError::invalid(Phase::Devices, "the device set and the volume disagree")
}

/// Builds one block device over an already-open store.
pub(super) fn block(
    role: BlockRole,
    file: File,
    read_only: bool,
    no_flush: bool,
    name: &[u8],
    transfer: TransferShape,
) -> Result<BlockDevice, MachineError> {
    let backend = FileBackend::new(file, read_only)
        .map_err(|error| MachineError::io(Phase::Devices, &error))?
        .with_no_flush(no_flush);
    BlockDevice::new(role, Box::new(backend), BLOCK_SIZE, serial(name), transfer)
        .map_err(|error| MachineError::new(Phase::Devices, MachineErrorKind::Block(error)))
}
