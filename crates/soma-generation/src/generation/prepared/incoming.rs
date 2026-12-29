//! The private `.incoming` staging root: exclusive staging directories and crash reclamation.
//!
//! Every staging directory directly under `.incoming` is held by an exclusive lock on the
//! directory itself for as long as its owner lives. The kernel drops that lock when the owner
//! exits for any reason, so a directory whose lock can be taken belongs to nobody. Process
//! identifiers are not evidence of that: they repeat, and two containers sharing one store can
//! both be process 1. Creating a directory and claiming an abandoned one both happen under the
//! `.incoming` lock, so a directory is never seen between its creation and its lock. Removing a
//! claimed directory happens outside it, because an abandoned stage can hold many gigabytes.

use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    PreparedPublishError, PreparedPublishErrorKind,
    tree::{require_real_dir, sync_directory, verify_err},
};

pub(super) const INCOMING: &str = ".incoming";
const PUBLISH_LABEL: &str = "publish";
/// Staging names this store's own publisher and host-local compiler create under `.incoming`.
/// Anything else there belongs to another tool and is left alone.
const RECLAIMABLE_PREFIXES: [&str; 2] = ["publish-", "compile-"];
/// Names tried before giving up on finding an unused staging directory.
const MAX_ATTEMPTS: u64 = 1024;
/// Abandoned directories one publish claims; each holds a descriptor until it is removed.
const MAX_CLAIMS: usize = 64;

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// Private staging directory removed on drop unless committed.
pub(super) struct StagingGuard {
    path: Option<PathBuf>,
    /// The lock that marks a directory under `.incoming` as owned by a live publisher.
    lease: Option<File>,
}

impl StagingGuard {
    /// Creates a private directory in a parent this process already owns.
    pub(super) fn create(parent: &Path, label: &str) -> Result<Self, PreparedPublishError> {
        let path = create_unused(parent, label)?;
        let guard = Self {
            path: Some(path),
            lease: None,
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(guard.path(), fs::Permissions::from_mode(0o700))
                .map_err(|_| unavailable("failed to restrict permissions on staging directory"))?;
        }
        Ok(guard)
    }

    /// Reclaims staging directories whose owners are gone, then creates one owned by this call.
    pub(super) fn create_in_incoming(incoming: &Path) -> Result<Self, PreparedPublishError> {
        // Removed before creation, so a full filesystem can still recover.
        for (path, lease) in claim_abandoned(incoming)? {
            // Best effort: what cannot be removed costs space, and failing here costs the publish.
            let _ = fs::remove_dir_all(&path);
            drop(lease);
        }
        let _lock = lock_incoming(incoming)?;
        let mut guard = Self::create(incoming, PUBLISH_LABEL)?;
        let lease = File::open(guard.path())
            .map_err(|_| unavailable("private staging directory could not be opened"))?;
        lease
            .try_lock()
            .map_err(|_| unavailable("private staging directory could not be locked"))?;
        guard.lease = Some(lease);
        Ok(guard)
    }

    pub(super) fn path(&self) -> &Path {
        self.path.as_deref().expect("staging guard is active")
    }

    pub(super) fn take(&mut self) -> PathBuf {
        self.path.take().expect("staging guard is active")
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
        // Released only after the directory is gone, so no reclaimer races this removal.
        drop(self.lease.take());
    }
}

/// Takes the exclusive lock that serializes every change to `.incoming` and every commit.
pub(super) fn lock_incoming(incoming: &Path) -> Result<File, PreparedPublishError> {
    let lock =
        File::open(incoming).map_err(|_| unavailable(".incoming lock file could not be opened"))?;
    lock.lock()
        .map_err(|_| unavailable(".incoming exclusive lock could not be acquired"))?;
    Ok(lock)
}

/// Creates a directory under an unused name; a name left behind by a killed process is skipped.
fn create_unused(parent: &Path, label: &str) -> Result<PathBuf, PreparedPublishError> {
    for _ in 0..MAX_ATTEMPTS {
        let seq = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{label}-{}-{seq}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => break,
        }
    }
    Err(unavailable("failed to create private staging directory"))
}

/// Claims staging directories no live process holds, up to [`MAX_CLAIMS`].
///
/// The `.incoming` lock is released on return. Each returned lock keeps every other reclaimer away
/// from its directory until the caller has removed it.
fn claim_abandoned(incoming: &Path) -> Result<Vec<(PathBuf, File)>, PreparedPublishError> {
    let _lock = lock_incoming(incoming)?;
    let Ok(entries) = fs::read_dir(incoming) else {
        return Ok(Vec::new());
    };
    let mut claimed = Vec::new();
    for entry in entries.flatten() {
        if claimed.len() == MAX_CLAIMS {
            break;
        }
        let name = entry.file_name();
        let reclaimable = name.to_str().is_some_and(|name| {
            RECLAIMABLE_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        });
        if !reclaimable || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        // An owner that finished between the open and the lock has already removed its directory.
        // That name may be reused once the `.incoming` lock is released, so it is not claimed.
        if let Ok(lease) = File::open(&path)
            && lease.try_lock().is_ok()
            && fs::symlink_metadata(&path).is_ok()
        {
            claimed.push((path, lease));
        }
    }
    Ok(claimed)
}

fn unavailable(detail: &str) -> PreparedPublishError {
    PreparedPublishError::new(PreparedPublishErrorKind::StoreUnavailable, detail)
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// Ensures `<store_root>/.incoming` exists as a private non-symlink directory.
pub(super) fn ensure_incoming_dir(store_root: &Path) -> Result<PathBuf, PreparedPublishError> {
    require_real_dir(store_root, "prepared store root")?;
    let incoming = store_root.join(INCOMING);
    // Made first and looked at after, so of two publishers on a new store the slower one goes on
    // with the directory of the other.
    match create_private_dir(&incoming) {
        Ok(()) => sync_directory(store_root)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => {
            return Err(unavailable(
                "failed to create .incoming directory in prepared store",
            ));
        }
    }
    let meta = fs::symlink_metadata(&incoming)
        .map_err(|_| unavailable(".incoming inside prepared store cannot be described"))?;
    if meta.file_type().is_symlink() {
        return Err(verify_err(
            ".incoming inside prepared store is a symbolic link",
        ));
    }
    if !meta.is_dir() {
        return Err(unavailable(
            ".incoming inside prepared store is not a directory",
        ));
    }
    Ok(incoming)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishers_that_meet_on_a_new_store_all_get_its_private_staging_root() {
        for _ in 0..100 {
            let store = tempfile::tempdir().expect("store");
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        start.wait();
                        ensure_incoming_dir(store.path()).expect("staging root");
                    });
                }
            });
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = fs::metadata(store.path().join(INCOMING))
                    .expect("made")
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o700);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_a_file_in_the_place_of_the_staging_root_is_refused() {
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        let store = tempfile::tempdir().expect("store");
        let incoming = store.path().join(INCOMING);
        std::os::unix::fs::symlink(elsewhere.path(), &incoming).expect("link");
        assert!(ensure_incoming_dir(store.path()).is_err());
        fs::remove_file(&incoming).expect("unlinked");
        fs::write(&incoming, b"").expect("file");
        assert!(ensure_incoming_dir(store.path()).is_err());
    }

    #[test]
    fn claimed_stages_are_removed_without_holding_the_incoming_lock() {
        let root = tempfile::tempdir().expect("incoming");
        let stage = root.path().join("publish-1-0");
        fs::create_dir(&stage).expect("abandoned stage");

        let claimed = claim_abandoned(root.path()).expect("claim");
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].0, stage);

        // The claim is still held, yet another publisher can take the lock and leaves it alone.
        let other = File::open(root.path()).expect("open incoming");
        other.try_lock().expect("the incoming lock is free");
        drop(other);
        assert!(claim_abandoned(root.path()).expect("claim").is_empty());
    }
}
