//! What each sandbox asked for, kept on the host's disk so it outlives soma-api.
//!
//! The controller's list is memory, so an upgrade or a crash used to end every sandbox's sizing
//! and forget every range a user set. With a file named by [`remember_in`], every range is written
//! as it changes (a turn-off removes it), and read back when soma-api starts. A saved sandbox this
//! host no longer holds is dropped at its first reading, like any other.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};
use soma::InstanceId;

use super::{Policy, sandboxes};

/// The file under the state root that holds the saved sizing, inside the service's own
/// directory ([`soma_local::SERVICE_DIRECTORY`]) so the store never reads it as a record.
pub const FILE: &str = "api/autosize.json";
/// Where builds before SOMA#227 kept it: directly among the records, which made the store's
/// enumeration, and so every listing, fail as corrupt.
const LEGACY_FILE: &str = "autosize.json";

static PATH: OnceLock<PathBuf> = OnceLock::new();
/// Serialises writers, so two changes never interleave their writes.
static WRITING: Mutex<()> = Mutex::new(());

/// The saved form: each sized sandbox's range, and what a sandbox being suspended is owed.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Saved {
    #[serde(default)]
    pub sized: BTreeMap<String, Policy>,
    /// The memory each sandbox had before a suspension lowered it, in MiB ([`super::owed`]).
    #[serde(default)]
    pub owed_mb: BTreeMap<String, u64>,
}

/// Keeps the sizing in `path` from now on, and restores what it already holds.
///
/// Returns how many sandboxes were restored.
pub fn remember_in(path: PathBuf) -> usize {
    let saved = read(&path);
    let _ = PATH.set(path);
    super::owed::restore(saved.owed_mb);
    let mut restored = 0;
    for (instance, policy) in saved.sized {
        if let Ok(instance) = InstanceId::new(instance) {
            super::set_quiet(&instance, Some(policy));
            restored += 1;
        }
    }
    restored
}

/// Moves a saved sizing an earlier build left among the records to [`FILE`], once.
///
/// A file already at [`FILE`] is the newer one, so the old copy is then only removed. Either way
/// nothing is left in the record namespace, which is what lets the store list again.
pub fn adopt_legacy(state_root: &Path) {
    let legacy = state_root.join(LEGACY_FILE);
    let _ignored = std::fs::remove_file(legacy.with_extension("json.tmp"));
    if !legacy.exists() {
        return;
    }
    let current = state_root.join(FILE);
    let moved = if current.exists() {
        std::fs::remove_file(&legacy)
    } else {
        current
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::rename(&legacy, &current))
    };
    if let Err(error) = moved {
        eprintln!(
            "soma-api: the saved autosize settings could not be moved out of the records: {error}"
        );
    }
}

/// The saved sizing at `path`; an absent file is no saved sizing.
///
/// One that is there and cannot be read is moved beside itself as `autosize.json.damaged`, because
/// the next change writes the file anew and would leave nothing to recover the ranges from.
#[must_use]
pub fn read(path: &Path) -> Saved {
    let read = std::fs::read(path)
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(std::io::Error::other));
    let error = match read {
        Ok(saved) => return saved,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Saved::default(),
        Err(error) => error,
    };
    let aside = path.with_extension("json.damaged");
    let kept = match std::fs::rename(path, &aside) {
        Ok(()) => format!("it is kept as {}", aside.display()),
        Err(error) => format!("it could not be moved aside: {error}"),
    };
    eprintln!(
        "soma-api: the saved autosize settings cannot be read, so no sandbox on this host is \
         sized until its range is set again; {kept}: {error}"
    );
    Saved::default()
}

/// Writes the sizing as the controller holds it now, when a file was named.
pub fn save() {
    let Some(path) = PATH.get() else {
        return;
    };
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let saved = Saved {
        sized: sandboxes()
            .iter()
            .filter_map(|(instance, entry)| Some((instance.clone(), entry.policy?)))
            .collect(),
        owed_mb: super::owed::all(),
    };
    if let Err(error) = write(path, &saved) {
        eprintln!("soma-api: the autosize settings could not be saved: {error}");
    }
}

/// Writes `saved` to `path` through a temporary file, so neither a crash nor a power cut leaves
/// half a file, and one that was written stays written.
///
/// # Errors
///
/// Returns the failure to write, sync or rename the file.
pub fn write(path: &Path, saved: &Saved) -> std::io::Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(directory)?;
    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(saved).map_err(std::io::Error::other)?;
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)?;
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_sizing_reads_back_as_written() {
        let dir = std::env::temp_dir().join(format!("soma-autosize-saved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let mut saved = Saved::default();
        saved.sized.insert(
            "sbx-a".to_owned(),
            Policy {
                min_cpu: 1,
                max_cpu: 8,
                min_memory_mb: 2048,
                max_memory_mb: 16384,
            },
        );
        write(&path, &saved).unwrap();
        assert_eq!(read(&path), saved);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_file_is_no_saved_sizing_and_a_broken_one_is_kept_aside() {
        let dir = std::env::temp_dir().join(format!("soma-autosize-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read(&dir.join("absent.json")), Saved::default());
        std::fs::create_dir_all(dir.join(FILE).parent().unwrap()).unwrap();
        std::fs::write(dir.join(FILE), b"{not json").unwrap();
        assert_eq!(read(&dir.join(FILE)), Saved::default());
        // The next change writes the file anew, over what was there.
        write(&dir.join(FILE), &Saved::default()).unwrap();
        let aside = dir.join(FILE).with_extension("json.damaged");
        assert_eq!(std::fs::read(aside).unwrap(), b"{not json");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
