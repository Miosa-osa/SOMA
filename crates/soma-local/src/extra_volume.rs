//! Portable types for live extra data-volume attach and detach (`VolumeKind::Data`, slots `0..4`).

use serde::{Deserialize, Serialize};

/// Maximum number of dynamic extra data-volume slots on one sandbox (`/dev/vdd`..`/dev/vdg`).
pub const MAX_EXTRA_VOLUMES: u8 = 4;

/// Fixed guest block device names for extra data-volume slots `0..4`.
const DATA_VOLUME_DEVICES: [&str; 4] = ["vdd", "vde", "vdf", "vdg"];

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const _: () = assert!(MAX_EXTRA_VOLUMES == soma_hostd::EXTRA_VOLUME_SLOTS);

/// Fixed host-controlled parent mount directory inside the guest.
pub const EXTRA_VOLUME_MOUNT_PREFIX: &str = "/mnt/volumes";

/// Returns the fixed guest block device name (`vdd`..`vdg`) for `slot`.
#[must_use]
pub const fn data_volume_device(slot: u8) -> Option<&'static str> {
    if (slot as usize) < DATA_VOLUME_DEVICES.len() {
        Some(DATA_VOLUME_DEVICES[slot as usize])
    } else {
        None
    }
}

/// Returns the fixed guest mountpoint (`/mnt/volumes/<slot>`) for `slot`.
#[must_use]
pub fn data_volume_mount_point(slot: u8) -> Option<String> {
    (slot < MAX_EXTRA_VOLUMES).then(|| format!("{EXTRA_VOLUME_MOUNT_PREFIX}/{slot}"))
}

/// Confirmed outcome of a live extra data-volume attach or detach.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraVolumeSuccess {
    /// Hex-encoded volume identity.
    pub volume_id: String,
    /// Target slot (`0..4`).
    pub slot: u8,
    /// Guest block device (`vdd`..`vdg`).
    pub device: String,
    /// Guest mount point (`/mnt/volumes/<slot>`).
    pub mount_point: String,
    /// Whether the attachment is read-only.
    pub read_only: bool,
    /// Exact provisioned size in bytes (when known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Resulting state (`attached` or `detached`).
    pub state: String,
}

/// Typed refusal from a live extra data-volume attach or detach.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtraVolumeFailure {
    /// No host control socket is configured on this host.
    Unconfigured,
    /// No running machine host serves this Instance.
    NotFound,
    /// The sandbox is paused and cannot mount or unmount a volume.
    Paused,
    /// The Generation declares fewer extra volume slots than requested, or the guest predates them.
    SlotsUnavailable,
    /// The requested slot is outside `0..4`.
    InvalidSlot,
    /// The guest reported the mount point is busy (open files or processes) during detach.
    Busy,
    /// The volume or target slot is already attached.
    AlreadyAttached,
    /// The slot is not mounted.
    NotMounted,
    /// The backing image has an invalid filesystem superblock.
    InvalidFilesystem,
    /// The guest failed to mount or unmount the volume.
    MountFailed,
    /// The host daemon refused the volume change with its wire `soma_hostd::FailureCode`.
    HostRefused(u16),
    /// The host daemon, worker, or guest exchange failed.
    Unavailable,
    /// The request failed local validation (malformed id, size, or tenant).
    InvalidRequest,
}
