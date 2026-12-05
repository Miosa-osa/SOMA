//! The Instance-private writable head, and the paths one is cloned into.
//!
//! A head is the one artifact a launch cannot share: it is this Instance's disk, it is written
//! to, and it must not exist on the filesystem once its sandbox is gone. Everything here is
//! about paying for it once, from the quiesced template the snapshot carries, and about leaving
//! nothing behind on every path out.

use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::num::NonZeroUsize;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;

use soma::{BackendFailureKind, InstanceId};
use soma_storage::CloneError;

/// Gives this Instance a private writable head over an explicit template file.
///
/// The snapshot carries its own sterile overlay template, quiesced at the capture point, so a
/// restored Instance must clone that rather than the Candidate's untouched one.
pub(in crate::backend::kvm) fn private_head_from(
    template: std::fs::File,
    instance: &InstanceId,
) -> Result<std::fs::File, BackendFailureKind> {
    clone_or_copy(template, None, instance)
}

/// Gives this Instance a private writable head over the sterile overlay template.
///
/// On a reflink filesystem the head is a `FICLONE` of the template, which shares its extents
/// until they are written and so costs neither the time nor the space of a copy. Where the
/// filesystem cannot reflink, the bytes are copied instead: the head must still be private, so
/// the fallback is slower rather than absent, and the two paths produce the same head.
/// Clones one open template into a private head for `instance`, reflinking where it can.
///
/// On a reflink filesystem the head shares the template's extents until it is written, so it
/// costs neither the time nor the space of a copy. Where the filesystem cannot reflink the bytes
/// are copied instead: the head must still be private, so the fallback is slower rather than
/// absent, and both paths produce the same head.
fn clone_or_copy(
    template: std::fs::File,
    certified_digest: Option<[u8; 32]>,
    instance: &InstanceId,
) -> Result<std::fs::File, BackendFailureKind> {
    let directory = head_directory()?;
    let template = match certified_digest {
        Some(digest) => fanned(template, digest),
        None => template,
    };
    // A head name is lowercase, digits, and hyphen only, so the Instance identity is used as
    // it is rather than given a suffix the validator would reject.
    let name = soma_storage::HeadName::new(instance.as_str().to_ascii_lowercase())
        .map_err(|_| BackendFailureKind::Unavailable)?;
    match soma_storage::clone_head(
        template.as_fd(),
        directory.as_fd(),
        &name,
        // The head is unlinked before this function returns and is read only through the
        // descriptor handed to the machine, so there is nothing for a sync to publish and no
        // crash it should survive. Syncing it anyway pushed the filesystem log once per launch
        // and was almost the whole cost of giving an Instance its overlay.
        soma_storage::Durability::Ephemeral,
    ) {
        Ok(head) => {
            // The head is unlinked immediately: the open descriptor keeps it alive for the
            // machine, so nothing on the filesystem outlives the sandbox that owns it. A head
            // that could not be unlinked would outlive its sandbox with no owner and no record,
            // so it fails the Launch rather than being left behind.
            unlink(&directory, name.as_str())?;
            Ok(std::fs::File::from(head.into_fd()))
        }
        // Only the absence of the capability falls back. Every other failure is a real one and
        // must not be hidden behind a slow path that would succeed and look identical.
        Err(CloneError::ReflinkUnsupported | CloneError::CrossDevice) => {
            copied_head(template, &directory, name.as_str())
        }
        Err(_) => Err(BackendFailureKind::Unavailable),
    }
}

/// The root private heads are created under.
///
/// An operator names a reflink-capable directory to get the fast path; the default is the
/// ordinary temporary directory, which usually cannot reflink and therefore copies.
pub(in crate::backend::kvm) fn head_root() -> PathBuf {
    std::env::var_os("SOMA_HEAD_DIR").map_or_else(
        || std::env::temp_dir().join("soma-kvm-heads"),
        PathBuf::from,
    )
}

/// Whether the head root is a real directory only this broker can enter.
///
/// A head is vouched for at its own stamp only when no other identity could have reached it by
/// name between its creation and its unlink, which holds only under a private root.
pub(in crate::backend::kvm) fn head_root_is_private() -> bool {
    use std::os::unix::fs::MetadataExt as _;

    std::fs::symlink_metadata(head_root()).is_ok_and(|metadata| {
        let shared = metadata.mode() & 0o077 != 0;
        metadata.is_dir() && !shared && metadata.uid() == rustix::process::geteuid().as_raw()
    })
}

/// A shard of the head root, because creating and unlinking a head takes the directory's inode
/// lock and a cohort of a hundred launches otherwise queues on one directory.
fn head_directory() -> Result<std::fs::File, BackendFailureKind> {
    soma_storage::open_shard(
        &head_root(),
        count("SOMA_HEAD_SHARDS", soma_storage::DEFAULT_HEAD_SHARDS),
    )
    .map_err(|_| BackendFailureKind::Unavailable)
}

/// One independent physical copy of the template, when a warmed fan holds one.
///
/// Cloning from one template serializes every launch of a cohort on the refcount records of
/// that template's extents. A fan is warmed off the launch path; where it is absent this hands
/// back the template itself and the launch pays what it always paid.
fn fanned(template: std::fs::File, certified_digest: [u8; 32]) -> std::fs::File {
    let root = std::env::var_os("SOMA_TEMPLATE_FAN_DIR")
        .map_or_else(|| head_root().join("fan"), PathBuf::from);
    let copies = count(
        "SOMA_TEMPLATE_COPIES",
        soma_storage::DEFAULT_TEMPLATE_COPIES,
    );
    soma_storage::open_replica(&template, certified_digest, &root, copies).unwrap_or(template)
}

/// A positive count named by the environment, or the default this build ships.
fn count(variable: &str, fallback: usize) -> NonZeroUsize {
    std::env::var(variable)
        .ok()
        .and_then(|value| value.parse().ok())
        .and_then(NonZeroUsize::new)
        .unwrap_or_else(|| NonZeroUsize::new(fallback).unwrap_or(NonZeroUsize::MIN))
}

/// The fallback head: the same private bytes, copied rather than shared.
fn copied_head(
    mut template: std::fs::File,
    directory: &std::fs::File,
    name: &str,
) -> Result<std::fs::File, BackendFailureKind> {
    use std::os::unix::fs::OpenOptionsExt as _;

    let path = directory_path(directory)?.join(name);
    let mut options = std::fs::OpenOptions::new();
    // Private and never through a link, as the reflink path's head is.
    options
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW);
    let mut head = options
        .open(&path)
        .map_err(|_| BackendFailureKind::Unavailable)?;
    // A failed copy must not leave a partly written head named on the filesystem, so the
    // destination is removed before the failure is returned.
    if copy_template(&mut template, &mut head).is_err() {
        let _ignored = std::fs::remove_file(&path);
        return Err(BackendFailureKind::Unavailable);
    }
    std::fs::remove_file(&path).map_err(|_| BackendFailureKind::Unavailable)?;
    Ok(head)
}

/// Copy only data extents when the source filesystem exposes them. The new file's
/// untouched gaps read as zeros, including the hole after its last data extent.
pub(in crate::backend::kvm) fn copy_template(
    template: &mut std::fs::File,
    head: &mut std::fs::File,
) -> io::Result<()> {
    use rustix::{
        fs::{SeekFrom as Extent, seek},
        io::Errno,
    };

    let length = template.metadata()?.len();
    let mut data = seek(&*template, Extent::Data(0));
    if matches!(data, Err(Errno::INVAL | Errno::OPNOTSUPP)) {
        template.rewind()?;
        if io::copy(template, head)? != length {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        return Ok(());
    }
    loop {
        let start = match data {
            Ok(offset) => offset,
            Err(Errno::NXIO) => break,
            Err(error) => return Err(error.into()),
        };
        let end = seek(&*template, Extent::Hole(start))?.min(length);
        if start >= end {
            return Err(io::ErrorKind::InvalidData.into());
        }
        template.seek(SeekFrom::Start(start))?;
        head.seek(SeekFrom::Start(start))?;
        let span = end - start;
        if io::copy(&mut (&mut *template).take(span), head)? != span {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if end == length {
            break;
        }
        data = seek(&*template, Extent::Data(end));
    }
    head.set_len(length)
}

fn directory_path(directory: &std::fs::File) -> Result<PathBuf, BackendFailureKind> {
    let fd = directory.as_raw_fd();
    std::fs::read_link(format!("/proc/self/fd/{fd}")).map_err(|_| BackendFailureKind::Unavailable)
}

/// Removes one head by name relative to its shard directory without resolving `/proc/self/fd`.
fn unlink(directory: &std::fs::File, name: &str) -> Result<(), BackendFailureKind> {
    rustix::fs::unlinkat(directory.as_fd(), name, rustix::fs::AtFlags::empty())
        .map_err(|_| BackendFailureKind::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::{copied_head, copy_template};
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
    use std::os::unix::fs::MetadataExt as _;

    #[test]
    fn head_copy_preserves_sparse_ranges_across_the_copy_fallback() {
        let mut source = tempfile::tempfile().unwrap();
        let mut head = tempfile::tempfile().unwrap();
        let span = 1024 * 1024;
        source.set_len(8 * span).unwrap();
        source.seek(SeekFrom::Start(span)).unwrap();
        source.write_all(b"first extent").unwrap();
        source.seek(SeekFrom::Start(5 * span)).unwrap();
        source.write_all(b"second extent").unwrap();
        source.seek(SeekFrom::Start(2 * span)).unwrap();

        copy_template(&mut source, &mut head).unwrap();

        let metadata = head.metadata().unwrap();
        assert_eq!(metadata.len(), 8 * span);
        assert!(metadata.blocks() * 512 < span);
        let mut actual = Vec::new();
        head.rewind().unwrap();
        head.read_to_end(&mut actual).unwrap();
        let mut expected = Vec::new();
        source.rewind().unwrap();
        source.read_to_end(&mut expected).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn a_copied_head_is_private_like_a_reflinked_one() {
        let directory = tempfile::tempdir().unwrap();
        let handle = std::fs::File::open(directory.path()).unwrap();
        let mut template = tempfile::tempfile().unwrap();
        template.write_all(&[7_u8; 4096]).unwrap();
        let head = copied_head(template, &handle, "head").unwrap();
        assert_eq!(head.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(
            !directory.path().join("head").exists(),
            "the head is unlinked"
        );
    }
}
