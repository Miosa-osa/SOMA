//! Where the key that opens the Suspensions here lies, and what this host says of their disk.
//!
//! The key lies outside the store, so a copy of the store does not hold what opens it. As first
//! built it lay in the store; what was sealed under it there is still opened with it.

use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use soma_hostd::{suspension::store::Store, volume::placement::root_is_encrypted};

use super::{SuspensionFailure, store::Suspensions};
use crate::file_store::{SUSPENSION_DIRECTORY, SUSPENSION_KEY_FILE};

/// Names the host key file, which has to lie outside the suspension store.
const KEY_FILE_ENV: &str = "SOMA_SUSPENSION_KEY_FILE";
/// Names the device mapping of the encrypted disk that the suspension store has to be on.
///
/// Not the variable `soma-hostd` reads for its volumes: a host that sets that one may keep its
/// Suspensions elsewhere, and suspends today.
const ENCRYPTED_MOUNT_ENV: &str = "SOMA_SUSPENSION_ENCRYPTED_MOUNT";

/// What the operator of this host states about its suspension store.
#[derive(Clone, Default)]
pub(super) struct Stated {
    /// How long an expired Suspension is kept before a sweep destroys it.
    pub(super) expiry_grace: Duration,
    pub(super) key_file: Option<PathBuf>,
    pub(super) encrypted_mount: Option<String>,
}

impl Stated {
    fn from_env() -> Self {
        let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        Self {
            expiry_grace: super::grace::stated(),
            key_file: set(KEY_FILE_ENV).map(PathBuf::from),
            encrypted_mount: set(ENCRYPTED_MOUNT_ENV)
                .map(|name| name.to_string_lossy().into_owned()),
        }
    }
}

impl Suspensions {
    pub(crate) fn at(state_root: &Path) -> Self {
        Self::stated(state_root, Stated::from_env())
    }

    pub(super) fn stated(state_root: &Path, stated: Stated) -> Self {
        Self {
            root: state_root.join(SUSPENSION_DIRECTORY),
            default_key: state_root.join(SUSPENSION_KEY_FILE),
            stated,
        }
    }

    /// The key file in use.
    fn key(&self) -> &Path {
        self.stated.key_file.as_ref().unwrap_or(&self.default_key)
    }

    /// The store, sealing under the key of this host and opening also what an earlier one sealed.
    pub(super) fn store(&self) -> Store {
        // Where the key was before this host named a file, and where it was as first built.
        let mut earlier = vec![self.root.join("master.key")];
        if self.stated.key_file.is_some() {
            earlier.insert(0, self.default_key.clone());
        }
        Store::new(&self.root, self.key()).reading_also(earlier)
    }

    /// Refuses a key file that another identity of this host may read or replace the content of.
    ///
    /// Asked before something is sealed under it, and never by a resume: refusing the key there
    /// would strand what it already sealed. The file has to exist.
    pub(super) fn check_key_is_private(&self) -> Result<(), SuspensionFailure> {
        let key = std::fs::metadata(self.key())
            .map_err(|error| SuspensionFailure::Store(format!("the host key: {error}")))?;
        let owned = [0, rustix::process::geteuid().as_raw()].contains(&key.uid());
        let shared = key.mode() & 0o077 != 0;
        if owned && !shared {
            return Ok(());
        }
        Err(SuspensionFailure::Store(
            "the host key file has to belong to root or to the service's own user, with no \
             permission for its group or for others (mode 0600)"
                .to_owned(),
        ))
    }

    /// Refuses a key file that would not lie outside the store, which has to exist.
    ///
    /// Directories that are missing are made for the key, so the nearest one that is there says
    /// where it will lie: the store exists, so nothing missing can lead into it but a `..`.
    pub(super) fn check_key_file(&self) -> Result<(), SuspensionFailure> {
        let Some(key) = &self.stated.key_file else {
            return Ok(());
        };
        let named = key.is_absolute() && !key.components().any(|it| it == Component::ParentDir);
        let outside = |path: Option<&Path>| {
            let there = path.map_or(Err(ErrorKind::InvalidInput.into()), nearest)?;
            Ok::<_, std::io::Error>(!there.starts_with(self.root.canonicalize()?))
        };
        // The file as well as its directory: one that is there may be a link into the store.
        if named && outside(Some(key)).unwrap_or(false) && outside(key.parent()).unwrap_or(false) {
            return Ok(());
        }
        Err(SuspensionFailure::Store(format!(
            "{KEY_FILE_ENV} is not an absolute path, without `..`, outside the suspension store"
        )))
    }

    /// Refuses to write a guest's memory here in the clear, which every suspension and every
    /// resume does, when the host requires an encrypted disk for it and this is another.
    ///
    /// Like the rule for volumes, it compares the name of the mapping and not its type.
    pub(super) fn check_disk(&self) -> Result<(), SuspensionFailure> {
        let Some(mount) = &self.stated.encrypted_mount else {
            return Ok(());
        };
        match root_is_encrypted(&self.root, mount) {
            Ok(true) => Ok(()),
            Ok(false) => Err(SuspensionFailure::Store(format!(
                "the suspension store is not on /dev/mapper/{mount}, which {ENCRYPTED_MOUNT_ENV} \
                 requires"
            ))),
            Err(error) => Err(SuspensionFailure::Store(format!("mounts: {error}"))),
        }
    }
}

/// Where `path` lies, or the nearest directory above it that is there.
fn nearest(path: &Path) -> std::io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            found => return found,
        }
    }
    Err(ErrorKind::NotFound.into())
}
