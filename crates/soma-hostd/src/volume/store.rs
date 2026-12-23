//! The directory-backed volume store: one sidecar beside each file, records under a durable root.
//!
//! The state of the store is the file system, so a restart rebuilds it from the same sidecars the
//! reboot rebuild reads. The write-ahead records are append-only, one create-exclusive checksummed
//! file per sequence number, synced together with their directory before the append returns, which
//! is the protocol the worker ledger already uses.
//! This is the reference implementation of the volume bookkeeping; the offline repair it runs is
//! the [`VolumeRepair`] seam, whose real implementation invokes `e2fsck` on a real detached file.

use std::{
    collections::BTreeMap,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

use crate::{OperationId, RequestFingerprint, VolumeId};

use super::error::VolumeError;
use super::keyring::{HostKeyring, VolumeKeys};
use super::record::{VolumeRecord, VolumeRecordKind, now_nanos};
use super::repair::{RepairOutcome, RepairReceipt, VolumeRepair};
use super::service::{
    AttachOutcome, AttachRequest, DetachOutcome, DetachRequest, VOLUME_DEVICE, VolumeStore,
};
use super::sidecar::{VolumeSidecar, VolumeState};

/// The sparse ext4 file inside one volume directory.
pub const VOLUME_FILE: &str = "volume.img";
const WORKSPACE_RESTORE_PREFIX: &str = ".restore-";
/// The sidecar inside one volume directory.
pub const SIDECAR_FILE: &str = "volume.json";

/// A store whose truth is the file system, with an in-memory index rebuilt from the sidecars.
pub struct DirectoryVolumes {
    root: PathBuf,
    records: PathBuf,
    repairs: Box<dyn VolumeRepair + Send + Sync>,
    /// The per-volume data keys, sealed under this host's master key.
    keys: Box<dyn VolumeKeys + Send + Sync>,
    /// Whether this host's volume root is on its encrypted data mount.
    ///
    /// A host without one must not hold a persistent volume, because the file would sit on
    /// unencrypted disk: an attach is refused rather than a tenant's bytes written.
    encrypted: bool,
    /// Free bytes the volume root keeps for the volumes it already holds; see `require_room`.
    reserve: u64,
    state: Mutex<BTreeMap<VolumeId, VolumeSidecar>>,
    operations: Mutex<BTreeMap<OperationId, RequestFingerprint>>,
}

impl DirectoryVolumes {
    /// Opens or creates a store rooted at `root` with its records under `records`.
    ///
    /// The root must be on this host's encrypted data mount, which is what the attach path
    /// certifies before it writes a tenant's bytes; a host without one refuses every attach
    /// rather than serving a volume from unencrypted disk.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when a directory cannot be created, a sidecar cannot
    /// be read, or the mount table cannot be read to certify the root.
    pub fn open(
        root: &Path,
        records: &Path,
        repairs: Box<dyn VolumeRepair + Send + Sync>,
    ) -> io::Result<Self> {
        let name = super::placement::encrypted_mount_name(
            std::env::var(super::placement::ENCRYPTED_MOUNT_ENV)
                .ok()
                .as_deref(),
        );
        let encrypted = super::placement::root_is_encrypted(root, &name)?;
        Self::open_uncertified(root, records, repairs, encrypted)
    }

    /// Opens the store without consulting the mount table, for a caller that states the root.
    ///
    /// It is the seam the mount rule is tested through, and the constructor a caller that is not
    /// the host runtime names; a production host reaches [`Self::open`], which certifies the
    /// mount rather than trusting the caller.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] exactly as [`Self::open`] does.
    pub fn open_uncertified(
        root: &Path,
        records: &Path,
        repairs: Box<dyn VolumeRepair + Send + Sync>,
        encrypted: bool,
    ) -> io::Result<Self> {
        // The host's own keyring reads the master key from the encrypted mount and records
        // each sealed volume key under the durable record root.
        let keys = Box::new(HostKeyring::from_env(records));
        Self::open_with_keys(root, records, repairs, encrypted, keys)
    }

    /// Opens the store as [`Self::open_uncertified`] does, with the keyring the caller states.
    ///
    /// The keyring is part of opening because opening finishes interrupted destroys, and one
    /// finished against another keyring would leave the real key behind with no record of it.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] exactly as [`Self::open`] does.
    pub fn open_with_keys(
        root: &Path,
        records: &Path,
        repairs: Box<dyn VolumeRepair + Send + Sync>,
        encrypted: bool,
        keys: Box<dyn VolumeKeys + Send + Sync>,
    ) -> io::Result<Self> {
        // A root off its data mount is never made: under an unmounted mount point it would be an
        // empty skeleton on the system disk, and no volume can be attached there anyway.
        if encrypted {
            fs::create_dir_all(root)?;
        }
        fs::create_dir_all(records)?;
        let mut state = BTreeMap::new();
        let entries = match fs::read_dir(root) {
            Ok(entries) => Some(entries),
            Err(error) if !encrypted && error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        for entry in entries.into_iter().flatten() {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .and_then(|name| VolumeId::from_hex(name).ok())
                .is_none()
            {
                #[cfg(target_os = "linux")]
                if encrypted {
                    checkpoint::remove_interrupted_stage(&entry)?;
                }
                continue;
            }
            let path = entry.path().join(SIDECAR_FILE);
            if let Ok(bytes) = fs::read(&path)
                && let Ok(sidecar) = VolumeSidecar::decode(&bytes)
            {
                state.insert(sidecar.volume, sidecar);
            }
        }
        reclaim::forget_ended(records, &state);
        let store = Self {
            root: root.to_path_buf(),
            records: records.to_path_buf(),
            repairs,
            keys,
            encrypted,
            reserve: serve::create::VOLUME_ROOT_RESERVE,
            state: Mutex::new(state),
            operations: Mutex::new(BTreeMap::new()),
        };
        store.resume_destroys();
        Ok(store)
    }

    /// Sets the free bytes a new volume must leave on the volume root.
    #[must_use]
    pub const fn with_reserve(mut self, bytes: u64) -> Self {
        self.reserve = bytes;
        self
    }

    /// The directory holding one volume's file and sidecar.
    #[must_use]
    pub fn directory(&self, volume: VolumeId) -> PathBuf {
        self.root.join(volume.hex())
    }

    /// The volume's backing file.
    #[must_use]
    pub fn file(&self, volume: VolumeId) -> PathBuf {
        self.directory(volume).join(VOLUME_FILE)
    }

    /// Rejects a replay that presents a changed intent under an operation that already ran.
    fn check_operation(
        &self,
        operation: OperationId,
        fingerprint: RequestFingerprint,
    ) -> Result<(), VolumeError> {
        let mut operations = self
            .operations
            .lock()
            .map_err(|_| VolumeError::Ledger("operation lock"))?;
        match operations.get(&operation) {
            Some(seen) if *seen != fingerprint => Err(VolumeError::ChangedIntent),
            Some(_) => Ok(()),
            None => {
                operations.insert(operation, fingerprint);
                Ok(())
            }
        }
    }

    /// Appends one record and returns after its file and directory are synced.
    fn append(&self, record: &VolumeRecord) -> Result<(), VolumeError> {
        let directory = self.records.join(record.volume.hex());
        fs::create_dir_all(&directory).map_err(|_| VolumeError::Ledger("record directory"))?;
        let sequence = fs::read_dir(&directory)
            .map_err(|_| VolumeError::Ledger("record directory"))?
            .count();
        let path = directory.join(format!("{sequence:020}"));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .map_err(|_| VolumeError::Ledger("record file"))?;
        file.write_all(&record.encode())
            .map_err(|_| VolumeError::Ledger("record write"))?;
        file.sync_all()
            .map_err(|_| VolumeError::Ledger("record sync"))?;
        // A directory cannot be opened to sync it on Windows, as in the pool ledger.
        #[cfg(unix)]
        fs::File::open(&directory)
            .and_then(|handle| handle.sync_all())
            .map_err(|_| VolumeError::Ledger("record directory sync"))?;
        Ok(())
    }

    /// Writes the sidecar, which states the volume's durable state before it is acted on.
    fn write_sidecar(&self, sidecar: &VolumeSidecar) -> Result<(), VolumeError> {
        let directory = self.directory(sidecar.volume);
        fs::create_dir_all(&directory).map_err(|_| VolumeError::Ledger("volume directory"))?;
        let bytes = sidecar
            .encode()
            .map_err(|_| VolumeError::Ledger("sidecar"))?;
        let staging = directory.join(".sidecar.pending");
        let mut file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&staging)
            .map_err(|_| VolumeError::Ledger("sidecar staging"))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| VolumeError::Ledger("sidecar write"))?;
        drop(file);
        fs::rename(staging, directory.join(SIDECAR_FILE))
            .map_err(|_| VolumeError::Ledger("sidecar publication"))?;
        #[cfg(unix)]
        fs::File::open(&directory)
            .and_then(|file| file.sync_all())
            .map_err(|_| VolumeError::Ledger("sidecar directory sync"))?;
        Ok(())
    }

    /// Records one transition in the durable write-ahead records.
    fn transition(&self, kind: VolumeRecordKind, volume: VolumeId) -> Result<(), VolumeError> {
        self.append(&VolumeRecord::new(kind, volume))
    }

    /// Refuses a request the current sidecar does not allow.
    fn admit(existing: Option<&VolumeSidecar>, request: &AttachRequest) -> Result<(), VolumeError> {
        let Some(sidecar) = existing else {
            return Ok(());
        };
        match sidecar.state {
            VolumeState::Deleting => Err(VolumeError::Busy("a delete is in progress")),
            VolumeState::Attached | VolumeState::Detached
                if sidecar.instance != request.instance =>
            {
                Err(VolumeError::Busy("the volume belongs to another Instance"))
            }
            VolumeState::Attached | VolumeState::Detached => {
                if request.size_class_gib < sidecar.size_class_gib {
                    Err(VolumeError::Geometry(
                        "the requested class is below the volume's own",
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// A repair that always reports a clean filesystem, for a machine with no ext4 file to check.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CleanRepair;

impl VolumeRepair for CleanRepair {
    fn repair(&self, volume: VolumeId, _file: &Path) -> RepairReceipt {
        RepairReceipt::new(volume, RepairOutcome::Clean, 0, now_nanos())
    }
}

#[cfg(any(target_os = "linux", all(unix, test)))]
mod checkpoint;
mod reclaim;
mod serve;
mod workspace;

#[cfg(test)]
mod tests;
