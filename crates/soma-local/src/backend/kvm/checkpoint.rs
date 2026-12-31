//! Descriptor staging and durable publication for resident checkpoints.

mod discard;
mod export;
mod guest_note;
mod import;
mod import_stage;
mod workspace_import;
pub(crate) use export::open_export;
pub use export::{CheckpointArtifact, CheckpointExport};
pub(crate) use guest_note::guest_of;
pub(crate) use import::verify_import;
pub use import_stage::{ImportRefusal, ImportStage};
pub(crate) use workspace_import::import_cold_workspace;
mod attestation;
mod read;
mod records;
mod requested;
mod restore;
pub(super) mod retention;
mod room;
mod seal;
mod stage;
mod tenant;
mod usage;
pub(super) use attestation::{stamps_hold, vouch_head, vouch_staged_volume, vouch_volume};
pub(crate) use discard::{discard_checkpoint, finish_discards};
use read::{read_bounded, read_published, read_staged};
pub(crate) use records::kept_records;
pub(crate) use requested::{admit_requested, settle_requested, take_back};
pub(super) use restore::{RestoreArtifacts, refused, restore_artifacts};
pub(super) use room::require_room;
use stage::Stage;
pub(crate) use stage::sweep_captures;
pub(crate) use tenant::{record_tenants, tenant_of};
pub(crate) use usage::kept_checkpoints;

use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use soma::{GenerationId, InstanceId, OperationId};
use soma_hostd::{
    Reply, Request, VolumeId,
    client::HostClient,
    volume::{
        VolumeState,
        placement::{ENCRYPTED_MOUNT_ENV, encrypted_mount_name, root_is_encrypted},
    },
};
use soma_kvm::snapshot::{
    Digest,
    device_state::{DeviceSpecific, DeviceState},
    manifest::CheckpointManifest,
    section::SectionRole,
};
use soma_vmm::sandbox::{CheckpointJob, CheckpointSource};

use crate::{CheckpointFailure, CheckpointReceipt, checkpoint::CheckpointVolumeReceipt};

use super::{
    held::Held,
    identity::{generation_bytes, instance_bytes},
};

pub(super) const CHECKPOINT_CEILING: std::time::Duration = std::time::Duration::from_mins(15);
const ROOT_VARIABLE: &str = "SOMA_CHECKPOINT_DIR";
const METADATA_LIMIT: u64 = 8 * 1024 * 1024;
const STATE: &str = "state.somackp";
const MEMORY: &str = "memory.raw";
const OVERLAY: &str = "overlay.raw";
const VOLUME: &str = "volume.raw";
const RECEIPT: &str = "receipt.json";

struct VerifiedCheckpoint {
    receipt: CheckpointReceipt,
    cpu_template: Digest,
    sparse_digests: bool,
}

pub(super) fn perform(
    held: &mut Held,
    instance: &InstanceId,
    generation: &GenerationId,
    operation: &OperationId,
    (source, flush_millis): (CheckpointSource, Option<u32>),
    paused: bool,
) -> Result<CheckpointReceipt, CheckpointFailure> {
    let root = configured_root()?;
    if source.has_volume {
        let configured = std::env::var(ENCRYPTED_MOUNT_ENV).ok();
        let mount = encrypted_mount_name(configured.as_deref());
        if !root_is_encrypted(&root, &mount).map_err(|_| CheckpointFailure::Storage)? {
            return Err(CheckpointFailure::Unsupported);
        }
    }
    let published = root.join(format!("{}.{}", instance.as_str(), operation.as_str()));
    if let Some(receipt) = read_published(&published, instance, generation, operation)? {
        // An earlier attempt may have published it and failed before the rename was durable.
        seal::sync_published_dir(&published, &root)?;
        return Ok(receipt.receipt);
    }
    if paused {
        return Err(CheckpointFailure::Paused);
    }
    let volume_id = if source.has_volume {
        if super::scratch_volume::exists(instance) {
            None
        } else {
            Some(attached_workspace(instance)?)
        }
    } else {
        None
    };
    let stage = Stage::create(&root)?;
    let job = CheckpointJob {
        source,
        state: stage.open(STATE)?,
        memory: stage.open(MEMORY)?,
        overlay: source
            .has_overlay
            .then(|| stage.open(OVERLAY))
            .transpose()?,
        volume: source.has_volume.then(|| stage.open(VOLUME)).transpose()?,
        flush_millis,
    };
    let (reported, guest) = held.checkpoint(job)?;
    let receipt = read_staged(
        &stage.path,
        instance,
        generation,
        operation,
        Some(reported),
        volume_id,
    )?
    .receipt;
    guest_note::keep(&stage.path, guest);
    stage.publish(&root, &published, &receipt)?;
    // Each sealed artifact is recorded with the digest capture already verified; none is read.
    let sealed = |digest: &String| {
        let digest = GenerationId::new(digest.clone()).ok()?;
        generation_bytes(&digest).ok().map(Digest::from_bytes)
    };
    if let Some(memory) = sealed(&receipt.memory_digest) {
        let overlay = receipt.overlay_digest.as_ref().and_then(sealed);
        let volume = receipt.volume.as_ref().and_then(|vol| sealed(&vol.digest));
        attestation::record(&published, memory, overlay, volume);
    }
    Ok(receipt)
}

fn attached_workspace(instance: &InstanceId) -> Result<String, CheckpointFailure> {
    let socket =
        std::env::var_os(super::runtime::SOCKET_VARIABLE).ok_or(CheckpointFailure::Unsupported)?;
    let instance = soma_hostd::InstanceId::new(
        instance_bytes(instance).map_err(|_| CheckpointFailure::Storage)?,
    )
    .map_err(|_| CheckpointFailure::Storage)?;
    match HostClient::connect(&PathBuf::from(socket))
        .and_then(|client| client.call(&Request::VolumeOwned { instance }))
        .map_err(|_| CheckpointFailure::Storage)?
    {
        Reply::VolumeOwned { volume, state } if state == VolumeState::Attached.code() => {
            Ok(volume.hex())
        }
        _ => Err(CheckpointFailure::VolumeNotAttached),
    }
}

fn require_encrypted(path: &Path) -> Result<(), CheckpointFailure> {
    let configured = std::env::var(ENCRYPTED_MOUNT_ENV).ok();
    let mount = encrypted_mount_name(configured.as_deref());
    if !root_is_encrypted(path, &mount).map_err(|_| CheckpointFailure::Storage)? {
        return Err(CheckpointFailure::Unsupported);
    }
    Ok(())
}

fn published_path(root: &Path, receipt: &CheckpointReceipt) -> PathBuf {
    root.join(format!(
        "{}.{}",
        receipt.instance_id.as_str(),
        receipt.checkpoint_id.as_str()
    ))
}

fn configured_root() -> Result<PathBuf, CheckpointFailure> {
    let path = std::env::var_os(ROOT_VARIABLE).ok_or(CheckpointFailure::Unsupported)?;
    let path = PathBuf::from(path);
    let directory = File::open(&path).map_err(|_| CheckpointFailure::Storage)?;
    let meta = directory
        .metadata()
        .map_err(|_| CheckpointFailure::Storage)?;
    if !path.is_absolute() || !meta.is_dir() || meta.mode() & 0o077 != 0 {
        return Err(CheckpointFailure::Storage);
    }
    Ok(path)
}

pub(super) fn open_volume(
    source: &InstanceId,
    checkpoint: &OperationId,
) -> Result<File, CheckpointFailure> {
    let path = configured_root()?
        .join(format!("{}.{}", source.as_str(), checkpoint.as_str()))
        .join(VOLUME);
    open_private(&path)
}

fn open_private(path: &Path) -> Result<File, CheckpointFailure> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| CheckpointFailure::Storage)?;
    let meta = file.metadata().map_err(|_| CheckpointFailure::Storage)?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 {
        return Err(CheckpointFailure::Storage);
    }
    Ok(file)
}

/// The bytes that may still be written on the filesystem holding `path`.
fn free_bytes(path: &Path) -> Result<u64, CheckpointFailure> {
    let fs = rustix::fs::statvfs(path).map_err(|_| CheckpointFailure::Storage)?;
    Ok(fs.f_bavail.saturating_mul(fs.f_frsize))
}

fn file_len(path: &Path) -> Result<Option<u64>, CheckpointFailure> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() || meta.mode() & 0o077 != 0 {
                return Err(CheckpointFailure::Storage);
            }
            Ok(Some(meta.len()))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(CheckpointFailure::Storage),
    }
}

fn sync_directory(path: &Path) -> Result<(), CheckpointFailure> {
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| CheckpointFailure::Storage)
}

fn rename_new(source: &Path, destination: &Path) -> Result<(), CheckpointFailure> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        destination,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(|_| CheckpointFailure::Storage)
}
