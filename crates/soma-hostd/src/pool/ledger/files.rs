//! The files of one ledger directory: publication, ownership, a torn tail, and retirement.

use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use super::{LedgerError, RECORD_LEN, Record};

/// The file whose lock is the ownership of the directory.
const OWNER_FILE: &str = "owner.lock";
/// The sequences a retirement has decided to remove, eight big-endian bytes each.
const RETIRED_FILE: &str = "retired.list";
const UNPUBLISHED: &str = "tmp";

/// Takes exclusive ownership of the directory without waiting for it.
pub(super) fn own(root: &Path) -> Result<File, LedgerError> {
    let owner = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(OWNER_FILE))
        .map_err(|error| LedgerError::Open(error.kind()))?;
    match owner.try_lock() {
        Ok(()) => Ok(owner),
        Err(TryLockError::WouldBlock) => Err(LedgerError::Owned),
        Err(TryLockError::Error(error)) => Err(LedgerError::Open(error.kind())),
    }
}

/// Publishes one record under `seq`, whole or not at all.
pub(super) fn append(root: &Path, seq: u64, record: &Record) -> Result<(), LedgerError> {
    let failed = |error: io::Error| LedgerError::Write {
        seq,
        kind: error.kind(),
    };
    let staged = root.join(format!("{seq:016x}.{UNPUBLISHED}"));
    let path = record_path(root, seq);
    // A link refuses a name that exists, which a rename would silently replace.
    let linked =
        write_synced(&staged, &record.encode()).and_then(|()| fs::hard_link(&staged, &path));
    let _ = fs::remove_file(&staged);
    match linked {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(LedgerError::Contended { seq });
        }
        Err(error) => return Err(failed(error)),
    }
    sync_directory(root).map_err(|error| {
        let _ = fs::remove_file(&path);
        failed(error)
    })
}

/// Reads every record in sequence order, leaving out those a retirement has decided to remove.
pub(super) fn records(root: &Path) -> Result<Vec<(u64, Record)>, LedgerError> {
    let retired: BTreeSet<u64> = retired(root)
        .map_err(|error| LedgerError::Read(error.kind()))?
        .into_iter()
        .collect();
    sequences(root)?
        .into_iter()
        .filter(|seq| !retired.contains(seq))
        .map(|seq| {
            let bytes = read(root, seq)?;
            Record::decode(&bytes)
                .map(|record| (seq, record))
                .ok_or(LedgerError::Corrupt { seq })
        })
        .collect()
}

pub(super) fn sequences(root: &Path) -> Result<Vec<u64>, LedgerError> {
    let mut sequences = Vec::new();
    for entry in fs::read_dir(root).map_err(|error| LedgerError::Read(error.kind()))? {
        let entry = entry.map_err(|error| LedgerError::Read(error.kind()))?;
        let name = entry.file_name();
        if let Some(stem) = name.to_string_lossy().strip_suffix(".rec")
            && let Ok(seq) = u64::from_str_radix(stem, 16)
        {
            sequences.push(seq);
        }
    }
    sequences.sort_unstable();
    Ok(sequences)
}

/// Removes what an interrupted publication left under its temporary name.
pub(super) fn discard_unpublished(root: &Path) -> Result<(), LedgerError> {
    let failed = |error: io::Error| LedgerError::Open(error.kind());
    for entry in fs::read_dir(root).map_err(failed)? {
        let path = entry.map_err(failed)?.path();
        if path.extension().is_some_and(|kind| kind == UNPUBLISHED) {
            fs::remove_file(path).map_err(failed)?;
        }
    }
    Ok(())
}

/// Renames the records at the very end that were cut short, so they are kept but not read.
///
/// Earlier builds wrote a record in place, so a crash could leave its name with no bytes, some
/// of them, or a zero-filled block. A whole record that does not verify is damage rather than an
/// interrupted write, and so is a short one with a good record after it: both still fail closed.
pub(super) fn set_torn_tail_aside(root: &Path) -> Result<(), LedgerError> {
    for seq in sequences(root)?.into_iter().rev() {
        let bytes = read(root, seq)?;
        if bytes.len() >= RECORD_LEN && bytes.iter().any(|byte| *byte != 0) {
            break;
        }
        fs::rename(
            record_path(root, seq),
            root.join(format!("{seq:016x}.torn")),
        )
        .and_then(|()| sync_directory(root))
        .map_err(|error| LedgerError::Open(error.kind()))?;
    }
    Ok(())
}

/// Records durably that `sequences` are to be removed.
pub(super) fn intend_retirement(root: &Path, sequences: &[u64]) -> io::Result<()> {
    let bytes: Vec<u8> = sequences.iter().flat_map(|seq| seq.to_be_bytes()).collect();
    let staged = root.join(format!("{RETIRED_FILE}.{UNPUBLISHED}"));
    write_synced(&staged, &bytes)?;
    fs::rename(staged, root.join(RETIRED_FILE))?;
    sync_directory(root)
}

/// Removes every record a retirement decided on, then the decision itself.
pub(super) fn finish_retirement(root: &Path) -> io::Result<()> {
    let retired = retired(root)?;
    if retired.is_empty() {
        return Ok(());
    }
    for seq in retired {
        remove(&record_path(root, seq))?;
    }
    // The decision outlives the records it names, or a crash could bring some of them back.
    sync_directory(root)?;
    remove(&root.join(RETIRED_FILE))?;
    sync_directory(root)
}

fn retired(root: &Path) -> io::Result<Vec<u64>> {
    let bytes = match fs::read(root.join(RETIRED_FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let (sequences, []) = bytes.as_chunks::<8>() else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    Ok(sequences.iter().copied().map(u64::from_be_bytes).collect())
}

fn record_path(root: &Path, seq: u64) -> PathBuf {
    root.join(format!("{seq:016x}.rec"))
}

fn read(root: &Path, seq: u64) -> Result<Vec<u8>, LedgerError> {
    let mut bytes = Vec::with_capacity(RECORD_LEN + 1);
    File::open(record_path(root, seq))
        .and_then(|file| file.take(RECORD_LEN as u64 + 1).read_to_end(&mut bytes))
        .map_err(|error| LedgerError::Read(error.kind()))?;
    Ok(bytes)
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(unix)]
pub(super) fn sync_directory(root: &Path) -> io::Result<()> {
    File::open(root)?.sync_all()
}

/// A directory cannot be opened to sync it on Windows.
#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the unix twin can fail")]
pub(super) fn sync_directory(_root: &Path) -> io::Result<()> {
    Ok(())
}
