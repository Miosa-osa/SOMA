//! The Instance-private writable head, and the paths one is cloned into.
//!
//! A head is the one artifact a launch cannot share: it is this Instance's disk, it is written
//! to, and it must not exist on the filesystem once its sandbox is gone. Everything here is
//! about paying for it once, from the quiesced template the snapshot carries, and about leaving
//! nothing behind on every path out.

use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::num::NonZeroUsize;
use std::os::fd::AsFd as _;
use std::path::PathBuf;

use soma::BackendFailureKind;
use soma_storage::CloneError;

/// Gives one Instance a private writable head over an explicit template file.
///
/// The snapshot carries its own sterile overlay template, quiesced at the capture point, so a
/// restored Instance must clone that rather than the Candidate's untouched one.
pub(in crate::backend::kvm) fn private_head_from(
    template: std::fs::File,
) -> Result<std::fs::File, BackendFailureKind> {
    clone_or_copy(template, None, &head_directory()?)
}

/// Clones one open template into a private head under `directory`, reflinking where it can.
///
/// On a reflink filesystem the head shares the template's extents until it is written, so it
/// costs neither the time nor the space of a copy. Where the filesystem cannot reflink the bytes
/// are copied instead: the head must still be private, so the fallback is slower rather than
/// absent, and both paths produce the same head.
///
/// The head never has a name: the open descriptor keeps it alive for the machine, and nothing on
/// the filesystem outlives the sandbox that owns it, also when this process is killed here.
fn clone_or_copy(
    template: std::fs::File,
    certified_digest: Option<[u8; 32]>,
    directory: &std::fs::File,
) -> Result<std::fs::File, BackendFailureKind> {
    let template = match certified_digest {
        Some(digest) => fanned(template, digest),
        None => template,
    };
    match soma_storage::clone_unnamed_head(template.as_fd(), directory.as_fd()) {
        Ok(head) => Ok(std::fs::File::from(head.into_fd())),
        // Only the absence of the capability falls back. Every other failure is a real one and
        // must not be hidden behind a slow path that would succeed and look identical.
        Err(CloneError::ReflinkUnsupported | CloneError::CrossDevice) => {
            copied_head(template, directory)
        }
        Err(_) => Err(BackendFailureKind::Unavailable),
    }
}

/// The root private heads are created under.
///
/// An operator names a reflink-capable directory to get the fast path; the default is the
/// ordinary temporary directory, which usually cannot reflink and therefore copies.
pub(in crate::backend::kvm) fn head_root() -> PathBuf {
    named_head_root().unwrap_or_else(|| std::env::temp_dir().join("soma-kvm-heads"))
}

/// The head root an operator named, which unlike the default is on a disk meant to last.
pub(in crate::backend::kvm) fn named_head_root() -> Option<PathBuf> {
    std::env::var_os("SOMA_HEAD_DIR").map(PathBuf::from)
}

/// Whether the head root is a real directory only this broker can enter.
///
/// A head is vouched for at its own stamp only under a private root, so that nobody else can put
/// anything where heads are made (ADR 0069).
pub(in crate::backend::kvm) fn head_root_is_private() -> bool {
    use std::os::unix::fs::MetadataExt as _;

    std::fs::symlink_metadata(head_root()).is_ok_and(|metadata| {
        let shared = metadata.mode() & 0o077 != 0;
        metadata.is_dir() && !shared && metadata.uid() == rustix::process::geteuid().as_raw()
    })
}

/// A shard of the head root, so that a cohort of launches does not queue on one directory.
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
) -> Result<std::fs::File, BackendFailureKind> {
    let head = soma_storage::create_unnamed(directory.as_fd())
        .map_err(|_| BackendFailureKind::Unavailable)?;
    let mut head = std::fs::File::from(head);
    copy_template(&mut template, &mut head).map_err(|_| BackendFailureKind::Unavailable)?;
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

#[cfg(test)]
mod tests {
    use super::{clone_or_copy, copied_head, copy_template};
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
    use std::os::{fd::AsRawFd as _, unix::fs::MetadataExt as _};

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

    /// A process killed between naming a head and unlinking it left the file for good, and a later
    /// start of the same Instance failed on its name.
    #[test]
    fn a_head_is_private_and_never_has_a_name() {
        let directory = tempfile::tempdir().unwrap();
        let handle = std::fs::File::open(directory.path()).unwrap();
        let mut template = tempfile::tempfile().unwrap();
        template.write_all(&[7_u8; 4096]).unwrap();
        for make in [
            |template, handle: &_| clone_or_copy(template, None, handle),
            |template, handle: &_| copied_head(template, handle),
        ] {
            let mut head = make(template.try_clone().unwrap(), &handle).unwrap();
            let made = head.metadata().unwrap();
            assert_eq!((made.mode() & 0o777, made.nlink()), (0o600, 0));
            assert_eq!(
                rustix::fs::linkat(
                    rustix::fs::CWD,
                    format!("/proc/self/fd/{}", head.as_raw_fd()),
                    &handle,
                    "head",
                    rustix::fs::AtFlags::SYMLINK_FOLLOW
                ),
                Err(rustix::io::Errno::NOENT),
                "nor can it get one"
            );
            let mut bytes = Vec::new();
            head.rewind().unwrap();
            head.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, [7_u8; 4096]);
        }
        assert_eq!(directory.path().read_dir().unwrap().count(), 0);
    }
}
