//! The per-Instance durable data volume of ADR 0053 Step A.
//!
//! A volume is a distinct named object with its own device, its own explicit attach and detach
//! transactions, its own crash recovery, and its own deletion semantics, owned by the Host
//! Runtime rather than by the Instance, which is the shape ADR 0036 fixes.
//! This module owns the durable description of a volume, the write-ahead records its lifecycle
//! is built from, the rebuild that turns those records and the on-disk sidecars back into the
//! set of stopped volumes after a reboot, the offline repair receipt, the lifecycle seam the
//! daemon drives, and the placement rule that keeps those records off a volatile mount.
//! It owns no guest device logic and no host path outside the record root.

pub mod error;
pub mod ext4;
pub mod keyring;
pub mod mount;
pub mod placement;
pub mod readiness;
pub mod rebuild;
pub mod record;
pub mod repair;
pub mod service;
pub mod sidecar;
pub mod store;
pub(crate) mod tool;

pub use error::VolumeError;
pub use ext4::{Ext4, outcome_from_exit};
pub use keyring::{HostKeyring, KeyError, SealedKey, VolumeKeys};
pub use mount::{declared_mount_missing, refuse_missing_mount};
pub use placement::{
    DEFAULT_RECORD_DIR, DEFAULT_VOLUME_DIR, ENCRYPTED_MOUNT_ENV, RECORD_DIR_ENV, on_volatile_mount,
    record_dir, refuse_volatile,
};
pub use readiness::StoreReadiness;
pub use rebuild::{RebuildReport, StoppedVolume, rebuild};
pub use record::{
    VOLUME_RECORD_LEN, VOLUME_RECORD_MAGIC, VOLUME_RECORD_VERSION, VolumeRecord, VolumeRecordKind,
};
pub use repair::{
    CreateError, FORMAT_TOOL, REPAIR_TOOL, RepairOutcome, RepairReceipt, VolumeRepair,
};
pub use service::{
    AttachOutcome, AttachRequest, CheckpointVolumeBinding, CheckpointVolumeRequest,
    DataVolumeAttachment, DataVolumeBinding, DataVolumeDestroyRequest, DataVolumeSlotRequest,
    DataVolumeStageRequest, DetachOutcome, DetachRequest, VOLUME_DEVICE, VolumeBinding,
    VolumeStore, WorkspaceImportRequest, WorkspaceRestoreRequest,
};
pub use sidecar::{
    DATA_VOLUME_ALIGN_BYTES, DATA_VOLUME_DEVICES, EXTRA_VOLUME_SLOTS, MAX_DATA_VOLUME_BYTES,
    MAX_TENANT_BYTES, MIN_DATA_VOLUME_BYTES, PERSISTENCE_PATHS, SIDECAR_LEN, SIDECAR_MAGIC,
    SIDECAR_V2_LEN, SIDECAR_VERSION, SIDECAR_VERSION_DATA, SidecarError, UNASSIGNED_SLOT,
    VolumeKind, VolumeSidecar, VolumeState, data_volume_device, valid_data_size,
};
pub use store::{CleanRepair, DirectoryVolumes, SIDECAR_FILE, VOLUME_FILE};
