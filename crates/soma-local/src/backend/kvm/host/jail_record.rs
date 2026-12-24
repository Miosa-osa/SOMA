//! The record of the jails a machine host built, kept beside its socket until they are proven
//! gone.
//!
//! A host that could not prove its jail killed, reaped and removed keeps the Instance and tries
//! again when asked. But a host does not live for as long as its Instance may be asked about: it
//! ends when its guest ends, when nobody has used the machine for long enough, when its listener
//! fails, and when it is killed. Whoever is then asked to release the Instance finds no host, and
//! a host's own cgroup leaf says nothing of the jail's (SOMA#218).
//!
//! So the name of the jail's leaf is written here once the machine is launched, and a release
//! forgets each name only when it proved that jail gone. A release that finds no host reads it
//! and reclaims the jails itself, and so does the next host of the same Instance before it
//! launches. The record is
//! leaf names, one to a line: the jail's root is named by its leaf, and the roots come from the
//! reader's own configuration, so the file can direct a reader at nothing but jail leaves. More
//! than one is the jail of a launch that failed and whose teardown was not proven, beside the
//! machine's own.
//!
//! A host built before the record wrote none. Where no record is found, the leaf a launch that
//! claimed no prepared worker would have built for the Instance is looked for all the same, so
//! "no record" is not read as "no jail" for those. Such a host holds no lock on its leaf either,
//! so nothing here can tell its leaf from one whose supervisor is gone, and what is done about
//! it depends on who asks ([`Asked`]). The leaf of a prepared worker such a host claimed has a
//! name nothing here can derive, and is not found.

mod boot;
mod release;
mod unrecorded;

pub(in crate::backend::kvm) use release::release;
pub(in crate::backend::kvm) use unrecorded::Asked;
use unrecorded::unrecorded;

use std::{
    fs::{self, File},
    io::{ErrorKind, Read as _, Write as _},
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use soma::InstanceId;
use soma_jail::LeafName;

use crate::backend::kvm::{
    KvmBackend,
    jailed::{self, Anchors},
};

use super::channel;

/// The most leaves one record names: the machine's, and those failed launches left.
const MAX_LEAVES: usize = 4;
/// One more byte than the longest record: each leaf name and the line end after it.
const MAX_RECORD_BYTES: u64 = (MAX_LEAVES * 65 + 1) as u64;

fn path(socket: &Path) -> PathBuf {
    socket.with_extension("jail")
}

/// What is kept beside a socket.
enum Kept {
    Nothing,
    /// The leaves, and the file they were read from, held open so that no later record can be
    /// taken for this one.
    Leaves(Vec<LeafName>, File),
    /// Bytes that were read and are not a whole record, which proves nothing about any jail.
    Unreadable,
    /// A record that could not be opened or read this time, which says nothing about its bytes.
    Unseen,
}

fn kept(record: &Path) -> Kept {
    let mut file = match File::open(record) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Kept::Nothing,
        Err(_) => return Kept::Unseen,
    };
    let mut bytes = Vec::new();
    if (&mut file)
        .take(MAX_RECORD_BYTES)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Kept::Unseen;
    }
    // The line end is what says a name is whole: a name cut short is the name of another leaf.
    let leaves = bytes
        .strip_suffix(b"\n")
        .and_then(|names| std::str::from_utf8(names).ok())
        .and_then(|names| {
            names
                .split('\n')
                .map(|name| LeafName::new(name).ok())
                .collect::<Option<Vec<_>>>()
        })
        .filter(|leaves| leaves.len() <= MAX_LEAVES);
    leaves.map_or(Kept::Unreadable, |leaves| Kept::Leaves(leaves, file))
}

/// Writes down the jail `backend` holds `instance`'s machine in, when it holds it in one, and
/// every jail a launch in this process left without proving it gone, beside what the record
/// already names.
///
/// # Errors
///
/// There is a jail to write down and the record could not be written. The jails that were left
/// are then remembered again, for the release that follows.
pub(in crate::backend::kvm) fn note(
    socket: &Path,
    backend: &KvmBackend,
    instance: &InstanceId,
) -> Result<(), ()> {
    let left = jailed::take_left();
    let mut leaves: Vec<String> = backend.jail_leaf(instance).into_iter().collect();
    leaves.extend(left.iter().cloned());
    add(socket, &leaves).inspect_err(|()| remember(left))
}

/// Writes down the jails a launch that produced no machine left without proving them gone.
///
/// The host is about to leave with nothing to release, and its Instance is not owned by anyone:
/// the record is then all that keeps the next launch of the Instance off a jail that may still
/// hold a worker, and all a release that finds no host has to reclaim it from.
pub(in crate::backend::kvm) fn note_left(socket: &Path) {
    note_leaves(socket, &jailed::take_left());
}

/// [`note_left`], for the leaves given.
pub(super) fn note_leaves(socket: &Path, leaves: &[String]) {
    if add(socket, leaves).is_err() {
        eprintln!("soma: a jail whose teardown was not proven could not be written down");
    }
}

/// Hands back leaves that were taken to be written down and were not.
fn remember(leaves: Vec<String>) {
    for leaf in leaves {
        jailed::leave(leaf, false);
    }
}

/// Adds `new` to what the record names, and leaves the record as it is when that cannot be done.
///
/// The leaves already named come first and none is ever dropped to make room: a record that
/// would name more than it holds, and one that cannot be read, are not rewritten, and the caller
/// is refused.
fn add(socket: &Path, new: &[String]) -> Result<(), ()> {
    if new.is_empty() {
        return Ok(());
    }
    boot::sweep(socket, boot::this_boot().as_deref());
    let mut leaves = match kept(&path(socket)) {
        Kept::Nothing => Vec::new(),
        Kept::Leaves(already, _) => names(&already),
        Kept::Unreadable | Kept::Unseen => return Err(()),
    };
    for leaf in new {
        if !leaves.contains(leaf) {
            leaves.push(leaf.clone());
        }
    }
    write(socket, &leaves, || true)
}

fn names(leaves: &[LeafName]) -> Vec<String> {
    leaves.iter().map(|leaf| leaf.as_str().to_owned()).collect()
}

/// Replaces the record with `leaves`, which are some and no more than a record holds, while
/// `allowed` answers so under the directory's lock.
///
/// The record is whole or absent, whenever it is read and whatever stopped the machine first.
/// Its bytes are synced before the rename that names them, so a power loss cannot leave the name
/// on a file that is empty or cut short, which would read as a jail nobody can prove gone for as
/// long as the file stayed. The rename itself is not synced: a record lost with the restart
/// named a jail the restart ended. The rename is under the directory's lock, so a reader sees one
/// record or the other and [`settled`] cannot remove this one for the one it read.
fn write(socket: &Path, leaves: &[String], allowed: impl FnOnce() -> bool) -> Result<(), ()> {
    if leaves.is_empty() || leaves.len() > MAX_LEAVES {
        eprintln!(
            "soma: a jail record of {} leaves was not written",
            leaves.len()
        );
        return Err(());
    }
    let mut text = String::new();
    for leaf in leaves {
        text.push_str(leaf);
        text.push('\n');
    }
    let staged = socket.with_extension("jail-new");
    let written = File::create(&staged)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .is_ok();
    let renamed = written
        && channel::alone_in_directory(socket, || {
            allowed() && fs::rename(&staged, path(socket)).is_ok()
        }) == Ok(true);
    if !renamed {
        let _ignored = fs::remove_file(&staged);
        return Err(());
    }
    Ok(())
}

/// Removes the record named beside `socket` if it is the file `read`, and answers whether no
/// record `read` was read from is named there now. Asked under the directory's lock.
fn unlinked(socket: &Path, read: &File) -> bool {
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
}

/// Reclaims the jails an earlier host of this Instance left a record of, and answers whether
/// nothing is left of them: every jail it names is now proven gone, and it is forgotten.
///
/// Called only where no host answers for the Instance, or by the host that has just bound its
/// name. A record that cannot be read, a host that was not configured to build jails, and a jail
/// whose leaf will not drain or whose root will not go all answer `false`, every time they are
/// asked. Where there is no record, the jail a host built before the record would have left is
/// looked for by the name it would have, on a host configured to build jails, and dealt with as
/// `asked` says.
pub(in crate::backend::kvm) fn settled(
    socket: &Path,
    anchors: Option<&Anchors>,
    asked: Asked,
) -> bool {
    settled_in(socket, anchors, asked, boot::this_boot().as_deref())
}

/// [`settled`], for the boot `boot` names.
pub(super) fn settled_in(
    socket: &Path,
    anchors: Option<&Anchors>,
    asked: Asked,
    boot: Option<&str>,
) -> bool {
    boot::sweep(socket, boot);
    let (leaves, read) = match kept(&path(socket)) {
        Kept::Nothing => return unrecorded(socket, anchors, asked),
        Kept::Unreadable | Kept::Unseen => return false,
        Kept::Leaves(leaves, read) => (leaves, read),
    };
    if !anchors.is_some_and(|anchors| leaves.iter().all(|leaf| anchors.reclaimed(leaf))) {
        return false;
    }
    // A new host may have launched and written its own record since this one was read. The
    // file read is still open, so no other file has its identity, and the record is replaced
    // only under this lock.
    channel::alone_in_directory(socket, || unlinked(socket, &read)) == Ok(true)
}
