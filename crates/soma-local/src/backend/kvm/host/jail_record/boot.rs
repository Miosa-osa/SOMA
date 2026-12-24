//! What a restart of the machine leaves among the records, removed once per boot.
//!
//! A record is synced before it is named, but a file system is not obliged to be right about
//! that, and a host killed between staging a record and naming it leaves the staged file. After
//! a restart neither says anything: every process of every jail ended with the machine. A record
//! that cannot be read would still fail every release and every launch of its Instance for as
//! long as it stayed, so the first use of the directory in each boot removes what the boots
//! before it left unreadable or unnamed, and then leaves a mark named by the boot so it is done
//! once. Every record written after that mark is never taken for a leftover, and nothing is
//! decided by a clock.
//!
//! A whole record of an earlier boot is kept: it names a jail root that may still be there, and
//! reclaiming it finds its leaf gone and removes the root. So only bytes that were read and are
//! not a record are removed. A record that could not be opened or read may be whole, so a pass
//! that meets one removes nothing and leaves no mark, and the next use of the directory looks
//! again. Until a pass completes, a record being staged by one process can be removed by the
//! pass of another, and the write it belonged to is refused.

use std::{fs, path::Path};

use super::{Kept, channel, kept};

/// Where the kernel names this boot.
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
/// What the mark of a boot is named with, before the boot's own name.
const MARK: &str = "jail-records-of-boot-";

/// The name of this boot, when the kernel gives one that can name a file.
pub(super) fn this_boot() -> Option<String> {
    let id = fs::read_to_string(BOOT_ID).ok()?;
    let id = id.trim();
    let plain = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
    plain.then(|| id.to_owned())
}

/// Removes what earlier boots left in `socket`'s directory, unless this boot already has.
///
/// A boot that cannot be named sweeps nothing, and neither does a directory that cannot be
/// read or one that holds a record that could not be looked at: an unreadable record then goes
/// on proving nothing.
pub(super) fn sweep(socket: &Path, boot: Option<&str>) {
    let (Some(directory), Some(boot)) = (socket.parent(), boot) else {
        return;
    };
    let mark = directory.join(format!("{MARK}{boot}"));
    if mark.exists() {
        return;
    }
    let _ignored = channel::alone_in_directory(socket, || {
        // Another process may have swept while this one waited for the lock.
        let (false, Ok(entries)) = (mark.exists(), fs::read_dir(directory)) else {
            return;
        };
        let mut leftovers = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                return;
            };
            let (name, path) = (entry.file_name(), entry.path());
            let leftover = match path.extension().and_then(|extension| extension.to_str()) {
                Some("jail-new") => true,
                Some("jail") => match kept(&path) {
                    Kept::Unreadable => true,
                    // It may be whole, and what it names would be lost with it.
                    Kept::Unseen => return,
                    Kept::Nothing | Kept::Leaves(..) => false,
                },
                _ => name.to_str().is_some_and(|name| name.starts_with(MARK)),
            };
            if leftover {
                leftovers.push(path);
            }
        }
        for leftover in leftovers {
            if fs::remove_file(&leftover).is_err() {
                // Not marked, so the next use of the directory sweeps again.
                return;
            }
        }
        let _ignored = fs::File::create(&mark);
    });
}
