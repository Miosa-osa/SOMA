//! The lock files that let two services on one state root see each other's holds.
//!
//! A lock is an advisory one, so the kernel gives it back when the process that holds it dies.
//! There are two kinds of file. One that [`Lock::shared`] and [`Lock::try_alone`] take is one of a
//! fixed set and is never removed, so taking it needs no free inode once the file is there. One
//! that [`Lock::alone`] takes is named for a single resource and goes with its holder.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use super::{Owners, Resource, key};

/// How often a wait that has an end looks again: the kernel's own wait for a lock has none.
const LOOK_AGAIN: Duration = Duration::from_millis(20);

/// The directory beside the owner records that the lock files live in.
pub(super) const LOCKS: &str = "locks";

impl Owners {
    /// Makes the lock files of sandbox identities, so that a sweep of a state root that has no
    /// inode left later finds them there. One that is missing is made when it is needed.
    ///
    /// # Errors
    ///
    /// Returns the error of the first file that could not be made.
    pub fn prepare_locks(&self) -> io::Result<()> {
        for shard in 0..=u8::MAX {
            if let Some(path) = self.lock(Resource::Sandbox, &format!("{shard:02x}")) {
                open(&path)?;
            }
        }
        Ok(())
    }

    /// The file every service that keeps these records locks for one identity, or none when they
    /// are this process's alone.
    ///
    /// A volume has its own, because an attach holds it for as long as the host daemon takes and
    /// must not keep another volume waiting. Sandbox identities that begin with the same two
    /// digits share one of 256, as their records do in the state store.
    pub(super) fn lock(&self, resource: Resource, identity: &str) -> Option<PathBuf> {
        let directory = self.root.as_ref()?.join(LOCKS).join(resource.directory());
        let key = key(identity)?;
        Some(directory.join(match resource {
            Resource::Sandbox => key.get(..2).unwrap_or(&key),
            Resource::Volume => &key,
        }))
    }
}

/// One lock, given back when dropped.
#[derive(Debug)]
pub(super) struct Lock {
    file: File,
    /// The name to remove with the lock.
    named: Option<PathBuf>,
}

impl Lock {
    /// Shares the lasting file `path` with every other holder that shares it, after waiting for
    /// one that does not.
    pub(super) fn shared(path: &Path) -> io::Result<Self> {
        let file = open(path)?;
        file.lock_shared()?;
        Ok(Self { file, named: None })
    }

    /// Takes the lasting file `path` alone, or nothing while anybody else holds it.
    pub(super) fn try_alone(path: &Path) -> io::Result<Option<Self>> {
        let file = open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file, named: None })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Takes `path` alone, after waiting for every other holder, and removes it with the lock.
    /// Takes nothing when that lasts longer than `patience`.
    ///
    /// Whoever wins the lock of a removed file sees that the name no longer leads to it and opens
    /// it again, so every holder has the file the name leads to.
    pub(super) fn alone(path: &Path, patience: Duration) -> io::Result<Option<Self>> {
        let asked = Instant::now();
        loop {
            let file = open(path)?;
            match file.try_lock() {
                Ok(()) if leads_to(path, &file)? => {
                    let named = Some(path.to_owned());
                    return Ok(Some(Self { file, named }));
                }
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    let left = patience.saturating_sub(asked.elapsed());
                    if left.is_zero() {
                        return Ok(None);
                    }
                    thread::sleep(left.min(LOOK_AGAIN));
                }
                Err(TryLockError::Error(error)) => return Err(error),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Removed before it is let go of, so nobody else holds the file the name leads to.
        // Windows cannot remove a name another handle has open; there the file stays, and the
        // next holder reuses it.
        if let Some(named) = self.named.as_ref().filter(|_| cfg!(unix)) {
            let _ = fs::remove_file(named);
        }
        // Not left to the close: a child between its fork and its exec has the file open too.
        let _ = self.file.unlock();
    }
}

/// Opens the file at `path`, and makes it and its directory when they are not there.
fn open(path: &Path) -> io::Result<File> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// Whether `path` still names `file`.
#[cfg(unix)]
fn leads_to(path: &Path, file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt as _;

    let held = file.metadata()?;
    match fs::symlink_metadata(path) {
        Ok(named) => Ok(named.dev() == held.dev() && named.ino() == held.ino()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The name is never removed where [`Lock`] cannot remove it, so it always leads to the file.
#[cfg(not(unix))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "a look at the name can fail where there is one"
)]
const fn leads_to(_path: &Path, _file: &File) -> io::Result<bool> {
    Ok(true)
}
