//! The durable sidecar that describes one sandbox volume beside its backing file.
//!
//! Sidecar version 1 describes a slot-6 workspace volume (`VolumeKind::Workspace`) bound to one
//! Instance and Generation. Sidecar version 2 describes a portable account data volume
//! (`VolumeKind::Data`) for slots `7..=10` (`/dev/vdd..vdg`) that is bound to a tenant only and
//! moves freely across Instances and Generations on the same host.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::{GenerationId, InstanceId, VolumeId};

mod v1;
mod v2;

pub use v2::{SIDECAR_V2_LEN, UNASSIGNED_SLOT, valid_data_size};

/// Magic of one volume sidecar.
pub const SIDECAR_MAGIC: &[u8; 8] = b"SOMAVOL\0";
/// The version 1 sidecar schema (slot-6 workspace volumes).
pub const SIDECAR_VERSION: u16 = 1;
/// The version 2 sidecar schema (portable extra data volumes).
pub const SIDECAR_VERSION_DATA: u16 = 2;
/// The maximum tenant label a sidecar accepts.
pub const MAX_TENANT_BYTES: usize = 128;

/// Number of extra dynamic data-volume slots (`0..4`, mapping to `/dev/vdd..vdg`).
pub const EXTRA_VOLUME_SLOTS: u8 = 4;
/// Required byte alignment (4 KiB) for extra data-volume images.
pub const DATA_VOLUME_ALIGN_BYTES: u64 = 4096;
/// Minimum allowed byte size (4 MiB) for an ext4 extra data-volume image.
pub const MIN_DATA_VOLUME_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum allowed byte size (1 TiB) for an extra data-volume image.
pub const MAX_DATA_VOLUME_BYTES: u64 = 1_u64 << 40;
/// Guest block device names for extra data-volume slots `0..4`.
pub const DATA_VOLUME_DEVICES: [&str; 4] = ["vdd", "vde", "vdf", "vdg"];

/// Returns the guest block device name (`vdd`..`vdg`) for extra data-volume `slot`.
#[must_use]
pub const fn data_volume_device(slot: u8) -> Option<&'static str> {
    match slot {
        0 => Some("vdd"),
        1 => Some("vde"),
        2 => Some("vdf"),
        3 => Some("vdg"),
        _ => None,
    }
}

/// The fixed encoded size of one version 1 sidecar.
pub const SIDECAR_LEN: usize =
    8 + 2 + 1 + 16 + 16 + 32 + 2 + MAX_TENANT_BYTES + 4 + 16 + 8 + 8 + 32;

/// The persistent path set a Step A volume carries, in the manifest's order.
pub const PERSISTENCE_PATHS: [&str; 4] = [
    "/home/sandbox",
    "/workspace",
    "/var/lib/docker",
    "/opt/user",
];

/// Which kind of durable volume a sidecar describes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum VolumeKind {
    /// Slot 6 (`/dev/vdc`), owned by one Instance and bound to one Generation.
    #[default]
    Workspace = 0,
    /// Slots `7..=10` (`/dev/vdd..vdg`), owned by a tenant and portable across Instances/Generations.
    Data = 1,
}

impl VolumeKind {
    /// Decodes one kind code, or `None` when unknown.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Workspace,
            1 => Self::Data,
            _ => return None,
        })
    }

    /// Returns the stable wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// What a sidecar says about a volume's attachment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum VolumeState {
    /// A machine holds the volume; the file is open.
    Attached = 1,
    /// No machine holds the volume; the file is closed and the data is safe.
    Detached = 2,
    /// The volume is being destroyed; the decision is made and the reaper finishes it.
    Deleting = 3,
    /// A live attach of a `Data` volume is in flight before commit or abort.
    Staging = 4,
}

impl VolumeState {
    /// Decodes one state code, or `None` when this build does not know it.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            1 => Self::Attached,
            2 => Self::Detached,
            3 => Self::Deleting,
            4 => Self::Staging,
            _ => return None,
        })
    }

    /// Returns the stable wire code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Why a sidecar was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SidecarError {
    /// The byte length does not match the sidecar schema.
    Length,
    /// The magic does not match.
    Magic,
    /// The schema version is not supported by this build.
    Version,
    /// The trailing checksum does not match the body.
    Checksum,
    /// The state code is unknown or invalid for the schema version.
    State,
    /// The tenant is empty or longer than [`MAX_TENANT_BYTES`].
    Tenant,
    /// An identity is malformed or disagrees with the sidecar state.
    Identity,
    /// The volume kind code is unknown or disagrees with the schema version.
    Kind,
    /// The extra-volume slot is out of range or disagrees with the state.
    Slot,
    /// The flags byte carries unknown bits or disagrees with the state.
    Flags,
    /// The volume byte size is outside valid bounds or not 4 KiB-aligned.
    Size,
}

impl fmt::Display for SidecarError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length => formatter.write_str("volume sidecar has the wrong length"),
            Self::Magic => formatter.write_str("volume sidecar magic does not match"),
            Self::Version => formatter.write_str("volume sidecar version is not supported"),
            Self::Checksum => formatter.write_str("volume sidecar checksum does not match"),
            Self::State => formatter.write_str("volume sidecar state is unknown"),
            Self::Tenant => formatter.write_str("volume sidecar tenant is empty or too long"),
            Self::Identity => formatter.write_str("volume sidecar identity is malformed"),
            Self::Kind => formatter.write_str("volume sidecar kind is unknown"),
            Self::Slot => formatter.write_str("volume sidecar slot is invalid"),
            Self::Flags => formatter.write_str("volume sidecar flags are invalid"),
            Self::Size => formatter.write_str("volume sidecar size is invalid"),
        }
    }
}

impl std::error::Error for SidecarError {}

/// The durable description of one volume.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VolumeSidecar {
    /// Whether this volume is a slot-6 workspace or a portable extra data volume.
    pub kind: VolumeKind,
    /// The volume this sidecar describes.
    pub volume: VolumeId,
    /// The Instance bound to this volume (`Some` for Workspace; `None` when a Data volume is detached).
    pub instance: Option<InstanceId>,
    /// The Generation bound to a Workspace volume; always `None` for Data volumes.
    pub generation: Option<GenerationId>,
    /// The owning tenant label.
    pub tenant: String,
    /// The disk class in GiB (`Workspace`), or rounded-up GiB (`Data`).
    pub size_class_gib: u32,
    /// The exact provisioned disk size in bytes.
    pub size_bytes: u64,
    /// Extra data-volume slot (`0..4`) when `kind == Data` and attached/staging, else `None`.
    pub slot: Option<u8>,
    /// Whether the current attachment is read-only (`Data` volumes only).
    pub read_only: bool,
    /// The current attachment state.
    pub state: VolumeState,
    /// An opaque identifier of the per-volume data key; never key material.
    pub dek_id: [u8; 16],
    /// Unix nanoseconds when the volume was created.
    pub created_at_nanos: u64,
    /// Unix nanoseconds of the last recorded transition.
    pub last_transition_nanos: u64,
}

impl VolumeSidecar {
    /// Constructs a slot-6 `VolumeKind::Workspace` sidecar.
    #[must_use]
    #[allow(
        clippy::too_many_arguments,
        reason = "mirrors the fixed durable fields of one workspace sidecar"
    )]
    pub const fn workspace(
        volume: VolumeId,
        instance: InstanceId,
        generation: GenerationId,
        tenant: String,
        size_class_gib: u32,
        state: VolumeState,
        dek_id: [u8; 16],
        created_at_nanos: u64,
        last_transition_nanos: u64,
    ) -> Self {
        Self {
            kind: VolumeKind::Workspace,
            volume,
            instance: Some(instance),
            generation: Some(generation),
            tenant,
            size_class_gib,
            size_bytes: (size_class_gib as u64) << 30,
            slot: None,
            read_only: false,
            state,
            dek_id,
            created_at_nanos,
            last_transition_nanos,
        }
    }

    /// Encodes the sidecar with its trailing checksum (v1 for `Workspace`, v2 for `Data`).
    ///
    /// # Errors
    ///
    /// Returns [`SidecarError`] when any field violates its schema invariants.
    pub fn encode(&self) -> Result<Vec<u8>, SidecarError> {
        match self.kind {
            VolumeKind::Workspace => v1::encode(self),
            VolumeKind::Data => v2::encode(self),
        }
    }

    /// Decodes one exact sidecar (version 1 `Workspace` or version 2 `Data`).
    ///
    /// # Errors
    ///
    /// Returns a [`SidecarError`] for any malformed, short, long, unknown, or mismatched input.
    pub fn decode(bytes: &[u8]) -> Result<Self, SidecarError> {
        if bytes.len() < 8 {
            return Err(SidecarError::Length);
        }
        if &bytes[..8] != SIDECAR_MAGIC {
            return Err(SidecarError::Magic);
        }
        if bytes.len() != SIDECAR_LEN && bytes.len() != SIDECAR_V2_LEN {
            return Err(SidecarError::Length);
        }
        let body_len = bytes.len() - 32;
        let checksum: [u8; 32] = Sha256::digest(&bytes[..body_len]).into();
        if checksum != bytes[body_len..] {
            return Err(SidecarError::Checksum);
        }
        let version = u16::from_be_bytes(array(&bytes[8..10]));
        match (version, bytes.len()) {
            (SIDECAR_VERSION, SIDECAR_LEN) => v1::decode(bytes),
            (SIDECAR_VERSION_DATA, SIDECAR_V2_LEN) => v2::decode(bytes),
            (SIDECAR_VERSION | SIDECAR_VERSION_DATA, _) => Err(SidecarError::Length),
            _ => Err(SidecarError::Version),
        }
    }
}

fn array<const N: usize>(slice: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(slice);
    out
}

#[cfg(test)]
mod tests;
