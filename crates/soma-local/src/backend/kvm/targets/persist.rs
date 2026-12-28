//! The persisted desired set: written whole by rename, read at start.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
};

use sha2::{Digest as _, Sha256};

use crate::prewarm::{PERSISTED_FILE, PersistedTargets, PrewarmTarget};

/// Where the set is kept: the state root, and a copy that outlives it.
///
/// The state root may be a memory-backed mount that a reboot empties. The set is a wish and not
/// a record of anything running, so it is still right after one.
pub(super) struct Store {
    state_root: PathBuf,
    copy: Option<PathBuf>,
}

impl Store {
    /// The copy is under the head root an operator named, in a directory of this state root's
    /// own, because services with different state roots may share a head root.
    pub(super) fn new(state_root: &Path, head_root: Option<&Path>) -> Self {
        let copy = head_root.map(|root| {
            let digest = Sha256::digest(state_root.as_os_str().as_encoded_bytes());
            let key = u64::from_be_bytes(std::array::from_fn(|index| digest[index]));
            root.join("prewarm").join(format!("{key:016x}"))
        });
        Self {
            state_root: state_root.to_path_buf(),
            copy,
        }
    }

    /// The set in the state root, or the copy when the state root has none.
    ///
    /// What one of them has and the other lacks is written there, so a set made by an earlier
    /// build outlives the next reboot too.
    pub(super) fn load(&self) -> Result<Option<Vec<PrewarmTarget>>, String> {
        let Some(copy) = &self.copy else {
            return load(&self.state_root);
        };
        let held = load(&self.state_root)?;
        let (set, missing) = match held {
            Some(set) if load(copy).ok().flatten().as_ref() == Some(&set) => return Ok(Some(set)),
            Some(set) => (set, copy),
            None => match load(copy)? {
                Some(set) => (set, &self.state_root),
                None => return Ok(None),
            },
        };
        if let Err(reason) = made(missing).and_then(|directory| persist(directory, &set)) {
            eprintln!("soma: the prewarm set is kept in one place only: {reason}");
        }
        Ok(Some(set))
    }

    /// Replaces the set. The copy is first, so a set that was accepted is never without one.
    pub(super) fn save(&self, targets: &[PrewarmTarget]) -> Result<(), String> {
        if let Some(copy) = &self.copy {
            persist(made(copy)?, targets)?;
        }
        persist(&self.state_root, targets)
    }
}

/// `directory`, made if it is not there.
fn made(directory: &Path) -> Result<&Path, String> {
    std::fs::create_dir_all(directory)
        .map(|()| directory)
        .map_err(|error| format!("could not make its directory: {}", error.kind()))
}

/// Reads the persisted set. `Ok(None)` is no file; `Err` is a file that exists and cannot be used.
pub(super) fn load(directory: &Path) -> Result<Option<Vec<PrewarmTarget>>, String> {
    let path = directory.join(PERSISTED_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not read {PERSISTED_FILE}: {}", error.kind())),
    };
    let persisted: PersistedTargets = serde_json::from_slice(&bytes)
        .map_err(|_| format!("{PERSISTED_FILE} is not a valid prewarm set"))?;
    if persisted.version != 1 {
        return Err(format!("{PERSISTED_FILE} has an unknown version"));
    }
    Ok(Some(persisted.targets))
}

/// Writes the set to a temporary file and renames it, so a reader sees the old set or the new one.
pub(super) fn persist(directory: &Path, targets: &[PrewarmTarget]) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(&PersistedTargets {
        version: 1,
        targets: targets.to_vec(),
    })
    .map_err(|_| "the set could not be encoded".to_owned())?;
    let temporary = directory.join(format!("{PERSISTED_FILE}.tmp"));
    let _ = std::fs::remove_file(&temporary);
    let result = (|| -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&body)?;
        file.sync_all()?;
        std::fs::rename(&temporary, directory.join(PERSISTED_FILE))?;
        // The rename is durable once the directory is.
        std::fs::File::open(directory)?.sync_all()
    })();
    result.map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("could not persist the set: {}", error.kind())
    })
}
