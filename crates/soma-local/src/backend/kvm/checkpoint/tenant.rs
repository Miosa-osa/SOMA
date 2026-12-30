//! The tenant a published checkpoint belongs to, kept beside it.
//!
//! The service's owner records live under the state root, which a reboot of the host clears, and
//! the checkpoints do not. The tenant is an extended attribute of the published directory: it
//! moves with the directory when a discard retires it, and a build that does not know it still
//! removes the directory. A checkpoint without one is only answered to the platform once the
//! owner record is gone.

use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
};

use rustix::{
    fs::{XattrFlags, fgetxattr, fsetxattr},
    io::Errno,
};
use soma::InstanceId;

use super::configured_root;
use crate::CheckpointFailure;

const ATTRIBUTE: &str = "user.soma.tenant";
/// Longer than any tenant identity the service accepts.
const MAX_BYTES: usize = 256;

/// Records on every checkpoint that has no tenant the one `owner` names for its Instance.
///
/// One that cannot be recorded is named on the log and is looked at again by the next call.
pub(crate) fn record_tenants(owner: &dyn Fn(&InstanceId) -> Option<String>) {
    if let Ok(root) = configured_root() {
        record_in(&root, owner);
    }
}

fn record_in(root: &Path, owner: &dyn Fn(&InstanceId) -> Option<String>) {
    let kept = match kept(root) {
        Ok(kept) => kept,
        Err(error) => {
            eprintln!("soma: the kept checkpoints could not be listed: {error}");
            return;
        }
    };
    for (instance, path) in kept {
        if let Err(error) = record(&path, || owner(&instance)) {
            let instance = instance.as_str();
            eprintln!("soma: the tenant of a checkpoint of {instance} is not kept: {error}");
        }
    }
}

pub(super) fn record(path: &Path, owner: impl FnOnce() -> Option<String>) -> std::io::Result<()> {
    let Some(directory) = open(path)? else {
        return Ok(());
    };
    if read(&directory)?.is_some() {
        return Ok(());
    }
    let Some(tenant) = owner() else {
        return Ok(());
    };
    match fsetxattr(&directory, ATTRIBUTE, tenant.as_bytes(), XattrFlags::CREATE) {
        Ok(()) => directory.sync_all(),
        Err(Errno::EXIST) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// The tenant recorded on every checkpoint of `instance`, or `None` when it has none, or when one
/// of them has no tenant or another.
///
/// A checkpoint whose discard has not finished counts, so that the discard can be sent again.
pub(crate) fn tenant_of(instance: &InstanceId) -> Result<Option<String>, CheckpointFailure> {
    match configured_root() {
        Ok(root) => tenant_in(&root, instance),
        Err(CheckpointFailure::Unsupported) => Ok(None),
        Err(failure) => Err(failure),
    }
}

fn tenant_in(root: &Path, instance: &InstanceId) -> Result<Option<String>, CheckpointFailure> {
    let read_all = || -> std::io::Result<Vec<Option<String>>> {
        let mut tenants = Vec::new();
        for (_, path) in kept(root)?.into_iter().filter(|(of, _)| of == instance) {
            if let Some(directory) = open(&path)? {
                tenants.push(read(&directory)?);
            }
        }
        Ok(tenants)
    };
    let mut tenants = read_all().map_err(|_| CheckpointFailure::Storage)?;
    tenants.dedup();
    Ok(match tenants.as_mut_slice() {
        [tenant] => tenant.take(),
        _ => None,
    })
}

/// Every checkpoint in `root`, published or retired, with the Instance its name gives it.
pub(super) fn kept(root: &Path) -> std::io::Result<Vec<(InstanceId, PathBuf)>> {
    let mut kept = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let instance = name
            .to_str()
            .map(|name| name.strip_prefix(".discarded-").unwrap_or(name))
            .and_then(|name| name.split_once('.'))
            .and_then(|(instance, _)| InstanceId::new(instance).ok());
        kept.extend(instance.map(|instance| (instance, entry.path())));
    }
    Ok(kept)
}

/// Opens a checkpoint, or answers `None` for one whose discard finished meanwhile.
pub(super) fn open(path: &Path) -> std::io::Result<Option<File>> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path);
    match opened {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        opened => opened.map(Some),
    }
}

pub(super) fn read(directory: &File) -> std::io::Result<Option<String>> {
    let mut value = [0_u8; MAX_BYTES];
    match fgetxattr(directory, ATTRIBUTE, &mut value) {
        Ok(length) => String::from_utf8(value[..length].to_vec())
            .map(Some)
            .map_err(std::io::Error::other),
        Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkpoint_keeps_the_first_tenant_recorded_and_a_mixed_instance_has_none() {
        let root = tempfile::tempdir().expect("root");
        let id = |digit: &str| InstanceId::new(digit.repeat(32)).expect("instance");
        let publish = |instance: &InstanceId, checkpoint: &str| {
            let name = format!("{}.{}", instance.as_str(), checkpoint.repeat(32));
            fs::create_dir(root.path().join(&name)).expect("published");
            root.path().join(name)
        };
        let (mine, theirs) = (id("a"), id("b"));
        let first = publish(&mine, "1");
        publish(&theirs, "1");
        fs::write(root.path().join(format!("{}.x", "c".repeat(32))), b"").expect("a foreign entry");
        let tenant = |instance| tenant_in(root.path(), instance).expect("read");
        assert_eq!(tenant(&mine), None);

        record_in(root.path(), &|of| (of == &mine).then(|| "one".to_owned()));
        assert_eq!(tenant(&mine).as_deref(), Some("one"));
        assert_eq!(tenant(&theirs), None);

        // A discard that stopped half way is still the tenant's to finish.
        let retired = first.file_name().and_then(|name| name.to_str());
        let retired = format!(".discarded-{}", retired.expect("name"));
        fs::rename(&first, root.path().join(retired)).expect("retired");
        assert_eq!(tenant(&mine).as_deref(), Some("one"));

        publish(&mine, "2");
        record_in(root.path(), &|_| Some("two".to_owned()));
        assert_eq!(tenant(&mine), None, "two tenants captured under one id");
        assert_eq!(tenant(&theirs).as_deref(), Some("two"));
    }
}
