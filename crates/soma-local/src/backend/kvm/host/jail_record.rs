//! The record of the jail a machine host built, kept beside its socket until the jail is proven
//! gone.
//!
//! A host that could not prove its jail killed, reaped and removed keeps the Instance and tries
//! again when asked. But a host does not live for as long as its Instance may be asked about: it
//! ends when its guest ends, when nobody has used the machine for long enough, when its listener
//! fails, and when it is killed. Whoever is then asked to release the Instance finds no host, and
//! a host's own cgroup leaf says nothing of the jail's (SOMA#218).
//!
//! So the name of the jail's leaf is written here once the machine is launched and removed only
//! when a release proved the jail gone. A release that finds no host reads it and reclaims the
//! jail itself, and so does the next host of the same Instance before it launches. The leaf's
//! name is the whole record: the jail's root is named by it, and the roots come from the
//! reader's own configuration, so the file can direct a reader at nothing but a jail leaf.

use std::{
    fs::{self, File},
    io::{ErrorKind, Read as _, Write as _},
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use soma::{BackendFailureKind, CleanupEvidence, InstanceId};
use soma_jail::LeafName;

use crate::backend::kvm::{KvmBackend, jailed::Anchors, lifecycle::Force};

use super::channel;

/// One more byte than the longest leaf name and the line end after it.
const MAX_RECORD_BYTES: u64 = 66;

fn path(socket: &Path) -> PathBuf {
    socket.with_extension("jail")
}

/// What is kept beside a socket.
enum Kept {
    Nothing,
    /// The leaf, and the file it was read from, held open so that no later record can be taken
    /// for this one.
    Leaf(LeafName, File),
    /// Something that is not a whole record, which proves nothing about any jail.
    Unreadable,
}

fn kept(socket: &Path) -> Kept {
    let mut file = match File::open(path(socket)) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Kept::Nothing,
        Err(_) => return Kept::Unreadable,
    };
    let mut bytes = Vec::new();
    if (&mut file)
        .take(MAX_RECORD_BYTES)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Kept::Unreadable;
    }
    // The line end is what says the name is whole: a name cut short is the name of another leaf.
    let leaf = bytes
        .strip_suffix(b"\n")
        .and_then(|name| std::str::from_utf8(name).ok())
        .and_then(|name| LeafName::new(name).ok());
    leaf.map_or(Kept::Unreadable, |leaf| Kept::Leaf(leaf, file))
}

/// Writes down the jail `backend` holds `instance`'s machine in, when it holds it in one.
///
/// The record replaces whatever was there in one rename, under the directory's lock, so a reader
/// sees a whole record and [`settled`] cannot remove this one for the one it read. It is not
/// synced: it has to outlive this process, and after a host restart no jail is left to name.
///
/// # Errors
///
/// The machine is in a jail and the record could not be written.
pub(in crate::backend::kvm) fn note(
    socket: &Path,
    backend: &KvmBackend,
    instance: &InstanceId,
) -> Result<(), ()> {
    let Some(leaf) = backend.jail_leaf(instance) else {
        return Ok(());
    };
    let staged = socket.with_extension("jail-new");
    let written = File::create(&staged)
        .and_then(|mut file| file.write_all(format!("{leaf}\n").as_bytes()))
        .is_ok();
    let renamed = written
        && channel::alone_in_directory(socket, || fs::rename(&staged, path(socket)).is_ok())
            == Ok(true);
    if !renamed {
        let _ignored = fs::remove_file(&staged);
        return Err(());
    }
    Ok(())
}

/// Releases the machine as [`KvmBackend::cleanup_resident`] does, and forgets its jail only once
/// that release proved the jail gone.
///
/// Every way out of a machine host goes through this, so a host that leaves with its jail
/// unproven leaves the record that names it.
pub(in crate::backend::kvm) fn release(
    backend: &mut KvmBackend,
    instance: &InstanceId,
    force: Force,
    socket: &Path,
) -> Result<CleanupEvidence, BackendFailureKind> {
    let evidence = backend.cleanup_resident(instance, force)?;
    // Only the host that bound this name reaches here, and no other host of the Instance writes
    // a record while it is bound. A record that will not go names a jail that is gone, which
    // whoever reads it next finds out.
    let _ignored = fs::remove_file(path(socket));
    Ok(evidence)
}

/// Reclaims the jail an earlier host of this Instance left a record of, and answers whether
/// nothing is left of it: there was no record, or its jail is now proven gone and forgotten.
///
/// Called only where no host answers for the Instance, or by the host that has just bound its
/// name. A record that cannot be read, a host that was not configured to build jails, and a jail
/// whose leaf will not drain or whose root will not go all answer `false`, every time they are
/// asked.
pub(in crate::backend::kvm) fn settled(socket: &Path, anchors: Option<&Anchors>) -> bool {
    let (leaf, read) = match kept(socket) {
        Kept::Nothing => return true,
        Kept::Unreadable => return false,
        Kept::Leaf(leaf, read) => (leaf, read),
    };
    if !anchors.is_some_and(|anchors| anchors.reclaimed(&leaf)) {
        return false;
    }
    // A new host may have launched and written its own record since this one was read. The
    // file read is still open, so no other file has its identity, and the record is replaced
    // only under this lock.
    channel::alone_in_directory(socket, || {
        let (Ok(read), named) = (read.metadata(), fs::symlink_metadata(path(socket))) else {
            return false;
        };
        match named {
            Ok(named) if named.dev() == read.dev() && named.ino() == read.ino() => {
                fs::remove_file(path(socket)).is_ok()
            }
            // Replaced by a host that settled this one first, or already removed.
            Ok(_) => true,
            Err(error) => error.kind() == ErrorKind::NotFound,
        }
    }) == Ok(true)
}
