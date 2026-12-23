use std::{
    io::{Read, Seek as _, SeekFrom},
    path::Path,
};

use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
#[cfg(windows)]
use cap_std::fs::OpenOptionsExt as _;
use cap_std::fs::{Dir, File, OpenOptions};

use crate::{ImportError, ImportErrorKind, ImportPhase, digest, oci::Descriptor, root};

#[cfg(test)]
mod copy_tests;
pub(crate) mod ledger;
#[cfg(test)]
mod ledger_tests;
mod staged;

pub(crate) use staged::StagedObject;

/// A content-addressed store rooted in a private writer authority.
///
/// Portable Rust cannot hard-link an already-open file handle, so publication
/// links a staged name and then verifies the new destination before success.
/// An untrusted writer in `v1/tmp` can cause a failed import, while excluding
/// post-verification mutation through a retained writable handle and preserving
/// availability requires exclusive write authority over the whole store root.
pub(crate) struct Store {
    version: Dir,
    blobs: Dir,
    temporary: Dir,
    ledger: ledger::Ledger,
    /// Blobs this handle has read end to end to check their digest.
    hashed: std::sync::atomic::AtomicU64,
}

impl Store {
    pub(crate) fn open(path: &Path) -> Result<Self, ImportError> {
        let root = root::open_existing(path, ImportPhase::Publish, ImportErrorKind::StoreConflict)?;
        let version = ensure_dir(&root, "v1")?;
        let blob_root = ensure_dir(&version, "blobs")?;
        let blobs = ensure_dir(&blob_root, "sha256")?;
        let temporary = ensure_dir(&version, "tmp")?;
        let ledger = ledger::Ledger::load(&version);
        Ok(Self {
            version,
            blobs,
            temporary,
            ledger,
            hashed: std::sync::atomic::AtomicU64::new(0),
        })
    }

    pub(crate) fn put_descriptor(
        &self,
        source: &mut impl Read,
        descriptor: &Descriptor,
        maximum: u64,
        phase: ImportPhase,
    ) -> Result<(), ImportError> {
        self.stage_descriptor(source, descriptor, maximum, phase)?
            .publish()
    }

    pub(crate) fn put_bytes(
        &self,
        bytes: &[u8],
        media_type: &str,
        phase: ImportPhase,
    ) -> Result<Descriptor, ImportError> {
        let descriptor = Descriptor {
            media_type: media_type.to_owned(),
            digest: digest::bytes(bytes),
            size: u64::try_from(bytes.len())
                .map_err(|_| ImportError::new(phase, ImportErrorKind::LimitExceeded))?,
            platform: None,
        };
        self.put_descriptor(&mut &*bytes, &descriptor, descriptor.size, phase)?;
        Ok(descriptor)
    }

    pub(crate) fn open_blob(
        &self,
        descriptor: &Descriptor,
        phase: ImportPhase,
    ) -> Result<File, ImportError> {
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        self.open_blob_with(descriptor, phase, &options)
    }

    /// Opens a blob whose digest was already checked by an earlier admission, if it is unchanged.
    ///
    /// A blob that has the stamp the ledger recorded when its content was last hashed is the same
    /// bytes and is returned without being read. Any other blob is hashed in full exactly as
    /// [`Self::open_verified_blob`] does, and its stamp is then recorded for the next admission.
    /// The stamp returned is the one the content was verified under, if any (`Ledger::record_hashed`).
    pub(crate) fn open_admitted_blob(
        &self,
        descriptor: &Descriptor,
        maximum: u64,
        phase: ImportPhase,
    ) -> Result<(File, Option<ledger::Stamp>), ImportError> {
        if descriptor.size > maximum {
            return Err(ImportError::new(phase, ImportErrorKind::LimitExceeded));
        }
        let mut file = self.open_blob(descriptor, phase)?;
        let name = digest::hex(&descriptor.digest);
        let stamp = file.metadata().ok().and_then(|m| ledger::stamp_of(&m));
        if stamp.is_some_and(|stamp| self.ledger.knows(name, stamp)) {
            file.seek(SeekFrom::Start(0))
                .map_err(|_| ImportError::new(phase, ImportErrorKind::Io))?;
            return Ok((file, stamp));
        }
        self.hashed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (actual_digest, actual_size) = digest::reader(&mut file, descriptor.size, phase)?;
        if actual_digest != descriptor.digest || actual_size != descriptor.size {
            return Err(ImportError::new(phase, ImportErrorKind::StoreConflict));
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|_| ImportError::new(phase, ImportErrorKind::Io))?;
        let hashed = self.ledger.record_hashed(&self.version, name, stamp, &file);
        Ok((file, hashed))
    }

    pub(crate) fn open_verified_blob(
        &self,
        descriptor: &Descriptor,
        maximum: u64,
        phase: ImportPhase,
    ) -> Result<File, ImportError> {
        if descriptor.size > maximum {
            return Err(ImportError::new(phase, ImportErrorKind::LimitExceeded));
        }
        let mut file = self.open_blob(descriptor, phase)?;
        let (actual_digest, actual_size) = digest::reader(&mut file, descriptor.size, phase)?;
        if actual_digest != descriptor.digest || actual_size != descriptor.size {
            return Err(ImportError::new(phase, ImportErrorKind::StoreConflict));
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|_| ImportError::new(phase, ImportErrorKind::Io))?;
        Ok(file)
    }

    /// Reads one small object completely, rejecting anything above `maximum` bytes.
    pub(crate) fn read_bounded(
        &self,
        digest: &soma::OciDigest,
        maximum: usize,
        phase: ImportPhase,
    ) -> Result<Vec<u8>, ImportError> {
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        let file = self
            .blobs
            .open_with(digest::hex(digest), &options)
            .map_err(|_| ImportError::new(phase, ImportErrorKind::StoreConflict))?;
        let metadata = file
            .metadata()
            .map_err(|_| ImportError::new(phase, ImportErrorKind::Io))?;
        let size = usize::try_from(metadata.len())
            .map_err(|_| ImportError::new(phase, ImportErrorKind::LimitExceeded))?;
        if !metadata.is_file() || size > maximum {
            return Err(ImportError::new(phase, ImportErrorKind::LimitExceeded));
        }
        let mut bytes = Vec::with_capacity(size);
        (&file)
            .take(metadata.len())
            .read_to_end(&mut bytes)
            .map_err(|_| ImportError::new(phase, ImportErrorKind::Io))?;
        if bytes.len() != size {
            return Err(ImportError::new(phase, ImportErrorKind::Integrity));
        }
        Ok(bytes)
    }

    fn open_blob_with(
        &self,
        descriptor: &Descriptor,
        phase: ImportPhase,
        options: &OpenOptions,
    ) -> Result<File, ImportError> {
        let file = self
            .blobs
            .open_with(digest::hex(&descriptor.digest), options)
            .map_err(|_| ImportError::new(phase, ImportErrorKind::StoreConflict))?;
        let metadata = file
            .metadata()
            .map_err(|_| ImportError::new(phase, ImportErrorKind::Io))?;
        if !metadata.is_file() || metadata.len() != descriptor.size {
            return Err(ImportError::new(phase, ImportErrorKind::StoreConflict));
        }
        Ok(file)
    }

    pub(super) fn publish_staged(
        &self,
        name: &str,
        staged: File,
        descriptor: &Descriptor,
    ) -> Result<(), ImportError> {
        let destination = digest::hex(&descriptor.digest);
        let linked = self.temporary.hard_link(name, &self.blobs, destination);
        drop(staged);
        let _ = self.temporary.remove_file(name);
        match linked {
            Ok(()) => {
                if let Err(error) = self.accept_published(descriptor) {
                    self.remove_created(destination)?;
                    return Err(error);
                }
                sync_dir(&self.blobs)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.accept_published(descriptor)
            }
            Err(_) => Err(ImportError::new(ImportPhase::Publish, ImportErrorKind::Io)),
        }
    }

    fn remove_created(&self, name: &str) -> Result<(), ImportError> {
        self.blobs
            .remove_file(name)
            .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::StoreConflict))?;
        sync_dir(&self.blobs)
    }

    fn verify_existing(&self, descriptor: &Descriptor) -> Result<(), ImportError> {
        let mut file = self.open_blob(descriptor, ImportPhase::Publish)?;
        file.seek(SeekFrom::Start(0))
            .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::Io))?;
        let (actual, size) = digest::reader(&mut file, descriptor.size, ImportPhase::Publish)?;
        if actual != descriptor.digest || size != descriptor.size {
            return Err(ImportError::new(
                ImportPhase::Publish,
                ImportErrorKind::StoreConflict,
            ));
        }
        Ok(())
    }

    fn accept_published(&self, descriptor: &Descriptor) -> Result<(), ImportError> {
        self.verify_existing(descriptor)?;
        self.set_published_readonly(descriptor)?;
        self.verify_existing(descriptor)
    }

    #[cfg(windows)]
    fn set_published_readonly(&self, descriptor: &Descriptor) -> Result<(), ImportError> {
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
        let mut options = OpenOptions::new();
        options
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .follow(FollowSymlinks::No);
        let file = self.open_blob_with(descriptor, ImportPhase::Publish, &options)?;
        let mut permissions = file
            .metadata()
            .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::Io))?
            .permissions();
        permissions.set_readonly(true);
        file.set_permissions(permissions)
            .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::Io))
    }

    #[cfg(not(windows))]
    fn set_published_readonly(&self, descriptor: &Descriptor) -> Result<(), ImportError> {
        let file = self.open_blob(descriptor, ImportPhase::Publish)?;
        let mut permissions = file
            .metadata()
            .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::Io))?
            .permissions();
        permissions.set_readonly(true);
        file.set_permissions(permissions)
            .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::Io))
    }
}

fn ensure_dir(parent: &Dir, name: &str) -> Result<Dir, ImportError> {
    match parent.create_dir(name) {
        Ok(()) => sync_dir(parent)?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(ImportError::new(ImportPhase::Publish, ImportErrorKind::Io)),
    }
    parent
        .open_dir_nofollow(name)
        .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::StoreConflict))
}

#[cfg(not(windows))]
fn sync_dir(directory: &Dir) -> Result<(), ImportError> {
    directory
        .open(".")
        .and_then(|file| file.sync_all())
        .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::Io))
}

#[cfg(windows)]
fn sync_dir(directory: &Dir) -> Result<(), ImportError> {
    // Native Windows has no portable equivalent of fsync on an opened directory.
    directory
        .dir_metadata()
        .map(|_| ())
        .map_err(|_| ImportError::new(ImportPhase::Publish, ImportErrorKind::Io))
}
