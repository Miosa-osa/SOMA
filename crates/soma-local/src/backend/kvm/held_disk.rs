//! The disk space one live sandbox holds for its own writes.
//!
//! A private head has no name on the filesystem, so it is found through the process that holds
//! it: the only files a machine's process has open for writing, without a name, on the
//! filesystem of the head root. The kernel names a process's open files only to itself, to its
//! user while it may be traced, and to a privileged reader, so an unprivileged service cannot
//! measure a jailed worker and says that it does not know.

use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    os::{fd::AsFd as _, unix::fs::MetadataExt as _},
    path::Path,
};

use soma::InstanceId;
use soma_storage::fiemap::shared_bytes_unsynced;

use super::{boot::head_root, scratch_volume};

const BLOCK: u64 = 512;

/// Measures what the machine of `instance`, held by process `pid`, holds on the head root.
pub(crate) fn held_disk(instance: &InstanceId, pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let heads = heads_of(&Path::new("/proc").join(pid.to_string()), &head_root()).ok()??;
    let scratch = match File::open(scratch_volume::path(instance)) {
        Ok(file) => own_blocks(&file).ok()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(_) => return None,
    };
    Some(heads.saturating_add(scratch))
}

/// The blocks of the nameless files on the filesystem of `root` that `process` may write to, or
/// `None` when it has none, which says that its disk is somewhere this does not look.
fn heads_of(process: &Path, root: &Path) -> io::Result<Option<u64>> {
    let device = fs::metadata(root)?.dev();
    let mut seen = HashSet::new();
    let mut bytes = 0_u64;
    for entry in fs::read_dir(process.join("fd"))? {
        let path = entry?.path();
        // The mode of the link is what the descriptor was opened for.
        let writable = fs::symlink_metadata(&path).is_ok_and(|link| link.mode() & 0o200 != 0);
        let Ok(meta) = fs::metadata(&path) else {
            continue; // Closed since it was listed.
        };
        let head = writable && meta.is_file() && meta.nlink() == 0 && meta.dev() == device;
        if head && seen.insert(meta.ino()) {
            bytes = bytes.saturating_add(own_blocks(&File::open(&path)?)?);
        }
    }
    Ok((!seen.is_empty()).then_some(bytes))
}

/// The allocated blocks of `file` that no other file shares.
fn own_blocks(file: &File) -> io::Result<u64> {
    let allocated = file.metadata()?.blocks().saturating_mul(BLOCK);
    let shared = match shared_bytes_unsynced(file.as_fd()) {
        Err(error) if matches!(error.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOTTY)) => 0,
        shared => shared?,
    };
    Ok(allocated.saturating_sub(shared))
}

#[cfg(test)]
mod tests {
    use std::os::{
        fd::AsRawFd as _,
        unix::fs::{FileExt as _, symlink},
    };

    use super::*;

    const MIB: usize = 1 << 20;

    /// The whole length of the disk is what the plan gives; what is written is what is held.
    #[test]
    fn a_nameless_head_counts_once_with_its_own_blocks_and_nothing_else_does() {
        let root = tempfile::tempdir().expect("root");
        // What a process of its own has open, apart from the files of the tests beside this one.
        let process = tempfile::tempdir().expect("process");
        fs::create_dir(process.path().join("fd")).expect("descriptors");
        let opens = |number: &str, file: &File| {
            let of = format!("/proc/self/fd/{}", file.as_raw_fd());
            symlink(of, process.path().join("fd").join(number)).expect("open");
        };
        let named = File::create(root.path().join("named")).expect("named");
        named.write_all_at(&vec![5; MIB], 0).expect("written");
        opens("3", &named);
        assert_eq!(heads_of(process.path(), root.path()).expect("read"), None);

        let head = tempfile::tempfile_in(root.path()).expect("head");
        head.set_len(64 * MIB as u64).expect("sparse");
        head.write_all_at(&vec![5; 2 * MIB], 0).expect("written");
        head.sync_all().expect("synced");
        opens("4", &head);
        opens("5", &head);

        let bytes = heads_of(process.path(), root.path()).expect("read");
        assert_eq!(bytes.map(|bytes| bytes / MIB as u64), Some(2));
    }
}
