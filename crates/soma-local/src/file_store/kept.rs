//! The records of paused sandboxes on permanent disk, beside the checkpoints they resume from.
//!
//! A host may keep its state root in memory, and a reboot then leaves the checkpoint of a paused
//! sandbox without the record a restore is admitted from (ADR 0120).

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
};

use sha2::{Digest as _, Sha256};
use soma::{
    InstanceId, MAX_STATE_RECORD_BYTES, StateRecord, StateStoreFailure, StateStoreFailureKind,
};

use super::{
    document::Document,
    failure::{corrupt, unavailable},
    filesystem::{
        ensure_directory, existing_directory, reject_unsafe_existing_file, set_create_file_mode,
    },
};

/// The directory of the copies in the checkpoint root.
///
/// Every build skips a name that begins like this when it lists checkpoints, and none reads one
/// without a dot after it as a checkpoint whose discard has not finished.
const DIRECTORY: &str = ".discarded-records";
const HEADER: &str = "soma-paused-record";
const VERSION: &str = "1";
/// More than the header line of any version takes.
const MAX_HEADER_BYTES: usize = 256;

/// The checkpoints a kept record is worth keeping for.
pub(crate) trait Checkpoints: Send + Sync {
    /// Whether `instance` has a published checkpoint.
    fn has(&self, instance: &InstanceId) -> Result<bool, StateStoreFailure>;
    /// Every Instance that has one.
    fn instances(&self) -> Result<Vec<InstanceId>, StateStoreFailure>;
}

/// Where one state root keeps the records of its paused sandboxes.
pub(crate) struct KeptRecords {
    root: PathBuf,
    directory: PathBuf,
    checkpoints: Box<dyn Checkpoints>,
    keeps: bool,
}

impl KeptRecords {
    /// The records `state_root` keeps in the checkpoint root `root`.
    ///
    /// The directory is named by the machine and the state root, so neither another service on
    /// this checkpoint root nor another host the disk was moved to takes these records for its
    /// own. With `keeps` false nothing is kept, and what is there is handed back.
    #[cfg_attr(
        not(all(target_os = "linux", target_arch = "x86_64")),
        allow(dead_code, reason = "only a KVM host publishes checkpoints")
    )]
    pub(crate) fn new(
        root: &Path,
        machine: &str,
        state_root: &Path,
        checkpoints: Box<dyn Checkpoints>,
        keeps: bool,
    ) -> io::Result<Self> {
        let state_root = state_root.canonicalize()?;
        let mut hash = Sha256::new();
        hash.update(b"soma.paused-records.v1\0");
        hash.update(machine.trim().as_bytes());
        hash.update(b"\0");
        hash.update(state_root.as_os_str().as_encoded_bytes());
        let directory = root.join(DIRECTORY).join(&hex(&hash.finalize())[..32]);
        if machine.trim().is_empty() || !Document::can_name(&directory.join("0".repeat(32))) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            root: root.to_path_buf(),
            directory,
            checkpoints,
            keeps,
        })
    }

    pub(super) const fn keeps(&self) -> bool {
        self.keeps
    }

    pub(super) fn has_checkpoint(&self, instance: &InstanceId) -> Result<bool, StateStoreFailure> {
        self.checkpoints.has(instance)
    }

    pub(super) fn path(&self, instance: &InstanceId) -> PathBuf {
        self.directory.join(instance.as_str())
    }

    /// The copy of `instance`'s record, or `None` when there is none.
    ///
    /// A checkpoint root that is not there, or that others may write, has none: it is refused for
    /// the checkpoints as well.
    pub(super) fn read(
        &self,
        instance: &InstanceId,
    ) -> Result<Option<StateRecord>, StateStoreFailure> {
        let path = self.path(instance);
        if !is_private(&self.root) || !exists(&path)? {
            return Ok(None);
        }
        reject_unsafe_existing_file(&path)?;
        let mut bytes = Vec::new();
        File::open(&path)
            .and_then(|file| {
                file.take((MAX_HEADER_BYTES + MAX_STATE_RECORD_BYTES) as u64)
                    .read_to_end(&mut bytes)
            })
            .map_err(|_| unavailable())?;
        decode(instance, &bytes).map(Some)
    }

    /// Puts `record` in place of the copy there is, and returns once it is on the disk.
    pub(super) fn write(
        &self,
        instance: &InstanceId,
        record: &StateRecord,
    ) -> Result<(), StateStoreFailure> {
        if !is_private(&self.root) {
            return Err(unavailable());
        }
        let parent = self.root.join(DIRECTORY);
        for (directory, above) in [(&parent, &self.root), (&self.directory, &parent)] {
            if !existing_directory(directory)? {
                ensure_directory(directory)?;
                sync(above)?;
            }
        }
        // The Instance's lock is held, so no other writer has this name.
        let staged = self.directory.join(format!(".tmp-{}", instance.as_str()));
        let written = write_new(&staged, &encode(instance, record))
            .and_then(|()| fs::rename(&staged, self.path(instance)));
        if written.is_err() {
            let _ignored = fs::remove_file(&staged);
        }
        written.map_err(|_| unavailable())?;
        sync(&self.directory)
    }

    /// Removes the copy of `instance`'s record, if there is one.
    pub(super) fn remove(&self, instance: &InstanceId) -> Result<(), StateStoreFailure> {
        let path = self.path(instance);
        if exists(&path)? {
            remove_at(&path)
        } else {
            Ok(())
        }
    }

    /// Every Instance that has a copy or that one may be owed for.
    pub(super) fn candidates(&self) -> Result<Vec<InstanceId>, StateStoreFailure> {
        if !is_private(&self.root) {
            return Err(unavailable());
        }
        let mut instances = if self.keeps {
            self.checkpoints.instances()?
        } else {
            Vec::new()
        };
        match fs::read_dir(&self.directory) {
            Ok(entries) => {
                for entry in entries {
                    let name = entry.map_err(|_| unavailable())?.file_name();
                    instances.extend(name.to_str().and_then(|name| InstanceId::new(name).ok()));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(unavailable()),
        }
        instances.sort_unstable_by(|left, right| left.as_str().cmp(right.as_str()));
        instances.dedup();
        Ok(instances)
    }
}

/// Removes the copy at `path` and returns once that is on the disk.
///
/// A directory that is not there is a failure, not an absence: the disk may not be mounted.
pub(super) fn remove_at(path: &Path) -> Result<(), StateStoreFailure> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(unavailable()),
    }
    sync(path.parent().unwrap_or(path))
}

fn encode(instance: &InstanceId, record: &StateRecord) -> Vec<u8> {
    let digest = hex(&Sha256::digest(record.as_bytes()));
    let mut bytes = format!("{HEADER} {VERSION} {} {digest}\n", instance.as_str()).into_bytes();
    bytes.extend_from_slice(record.as_bytes());
    bytes
}

fn decode(instance: &InstanceId, bytes: &[u8]) -> Result<StateRecord, StateStoreFailure> {
    let end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(corrupt)?;
    let header = std::str::from_utf8(&bytes[..end]).map_err(|_| corrupt())?;
    let record = &bytes[end + 1..];
    let mut fields = header.split(' ');
    if fields.next() != Some(HEADER) {
        return Err(corrupt());
    }
    if fields.next() != Some(VERSION) {
        return Err(StateStoreFailure::new(
            StateStoreFailureKind::UnsupportedVersion,
        ));
    }
    if fields.next() != Some(instance.as_str())
        || fields.next() != Some(hex(&Sha256::digest(record)).as_str())
        || fields.next().is_some()
    {
        return Err(corrupt());
    }
    StateRecord::from_bytes(record.to_vec()).map_err(|_| corrupt())
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    set_create_file_mode(&mut options);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn exists(path: &Path) -> Result<bool, StateStoreFailure> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(unavailable()),
    }
}

/// Whether `root` is a directory nobody but its owner may enter.
fn is_private(root: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(root) else {
        return false;
    };
    #[cfg(unix)]
    let private = {
        use std::os::unix::fs::MetadataExt as _;
        let shared = metadata.mode() & 0o077;
        shared == 0
    };
    #[cfg(not(unix))]
    let private = true;
    private && metadata.is_dir()
}

/// Windows cannot open a directory to flush it, and keeps no record this way.
fn sync(directory: &Path) -> Result<(), StateStoreFailure> {
    if cfg!(windows) {
        return Ok(());
    }
    File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| unavailable())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}
