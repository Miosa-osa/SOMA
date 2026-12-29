//! The files of one ledger directory: publication, ownership, a torn tail, and retirement.

use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use super::{LedgerError, RECORD_LEN, Record};
use crate::WorkerId;

/// The file whose lock is the ownership of the directory.
const OWNER_FILE: &str = "owner.lock";
/// The workers a retirement has decided to remove, sixteen bytes each.
///
/// The decision names workers and not record sequences, because a build from before retirement
/// that runs between an interrupted pass and its resumption appends records this build never
/// listed, and reuses the sequences of the records the pass had already removed.
const RETIRED_FILE: &str = "retired.workers";
const WORKER_LEN: usize = 16;
/// The extension of a file that is not published yet; the next open removes it.
pub(super) const UNPUBLISHED: &str = "tmp";

/// Takes exclusive ownership of the directory without waiting for it.
pub(super) fn own(root: &Path) -> Result<File, LedgerError> {
    let _none_starting = crate::volume::tool::no_tool_starting();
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

/// Reads every record in sequence order, leaving out those of the workers a retirement has
/// decided to remove.
pub(super) fn records(root: &Path) -> Result<Vec<(u64, Record)>, LedgerError> {
    let unread = |error: io::Error| LedgerError::Read(error.kind());
    let retired = retired(root).map_err(unread)?;
    let mut records = Vec::new();
    for seq in sequences(root)? {
        let bytes = read(root, seq).map_err(unread)?;
        let record = Record::decode(&bytes).ok_or(LedgerError::Corrupt { seq })?;
        if !retired.contains(&record.worker) {
            records.push((seq, record));
        }
    }
    Ok(records)
}

pub(super) fn sequences(root: &Path) -> Result<Vec<u64>, LedgerError> {
    listed(root).map_err(|error| LedgerError::Read(error.kind()))
}

fn listed(root: &Path) -> io::Result<Vec<u64>> {
    let mut sequences = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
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
        let bytes = read(root, seq).map_err(|error| LedgerError::Read(error.kind()))?;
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

/// Records durably that every record of `workers` is to be removed.
pub(super) fn intend_retirement(root: &Path, workers: &[WorkerId]) -> io::Result<()> {
    let bytes: Vec<u8> = workers.iter().flat_map(|id| *id.as_bytes()).collect();
    let staged = root.join(format!("{RETIRED_FILE}.{UNPUBLISHED}"));
    write_synced(&staged, &bytes)?;
    fs::rename(staged, root.join(RETIRED_FILE))?;
    sync_directory(root)
}

/// Finishes a retirement that was decided and not finished, from what the directory holds now.
///
/// Every record of a decided worker goes, whichever build wrote it and whenever.
/// A build from before retirement that ran since the pass was interrupted saw the oldest records
/// of such a worker as a worker that never closed, and appended its own reconciliation of it;
/// those records are of a decided worker too, so they go with the rest and leave no record
/// without its beginning.
/// A record of another worker stays, also under a sequence that the interrupted pass had freed
/// and that build then used again.
/// A record that cannot be decoded is left for the listing to refuse.
pub(super) fn finish_retirement(root: &Path) -> io::Result<()> {
    let retired = retired(root)?;
    if retired.is_empty() {
        return Ok(());
    }
    let mut decided = Vec::new();
    for seq in listed(root)? {
        let record = Record::decode(&read(root, seq)?);
        if record.is_some_and(|record| retired.contains(&record.worker)) {
            decided.push(seq);
        }
    }
    remove_retired(root, decided)
}

/// Removes `sequences`, which are every record of the decided workers, then the decision itself.
///
/// The newest record goes first, whatever order they are given in.
/// A build from before retirement does not read the decision and folds every record it finds,
/// and it refuses a record whose worker has no earlier one.
/// Removing from the newest end means that what an interrupted pass leaves is the oldest records
/// of each worker, which that build folds as a worker that never closed.
/// It then records its own reconciliation of that worker, which [`finish_retirement`] removes
/// when this build next opens the directory.
/// This holds across a power loss only where the filesystem makes directory changes durable in
/// the order they were made, as the journals of ext4 and XFS do; the unlinks are not synced
/// one by one.
pub(super) fn remove_retired(root: &Path, mut sequences: Vec<u64>) -> io::Result<()> {
    sequences.sort_unstable_by(|older, newer| newer.cmp(older));
    for seq in sequences {
        remove(&record_path(root, seq))?;
    }
    // The decision outlives the records it covers, or a crash could bring some of them back.
    sync_directory(root)?;
    remove(&root.join(RETIRED_FILE))?;
    sync_directory(root)
}

fn retired(root: &Path) -> io::Result<BTreeSet<WorkerId>> {
    let bytes = match fs::read(root.join(RETIRED_FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let (workers, []) = bytes.as_chunks::<WORKER_LEN>() else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    workers
        .iter()
        .map(|id| WorkerId::new(*id).map_err(|_| io::ErrorKind::InvalidData.into()))
        .collect()
}

fn record_path(root: &Path, seq: u64) -> PathBuf {
    root.join(format!("{seq:016x}.rec"))
}

fn read(root: &Path, seq: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(RECORD_LEN + 1);
    File::open(record_path(root, seq))?
        .take(RECORD_LEN as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
