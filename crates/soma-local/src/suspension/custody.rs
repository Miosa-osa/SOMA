//! Who holds a Suspension, and who holds the plaintext made from one.
//!
//! Every facade of every process on a state root shares one store, so both are held by a lock on a
//! file rather than by this process's memory: a lock ends with its holder, which is what tells a
//! Suspension being resumed from one whose resume died, and plaintext in use from plaintext a
//! crash left behind.
//!
//! A claim is taken for a resume, a discard and an expiry, so one Suspension has one of them at a
//! time. Before a resume launches it writes down, durably, which Instance it is launching. A mark
//! whose lock is free therefore names an Instance that may be running from this Suspension, and
//! whoever claims it next has to settle that before launching another.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use soma::{BackendFailureKind, InstanceId, ManagedFailure, OperationId};
use soma_hostd::SuspensionId;

use super::{ResumeRequest, SuspensionFailure, store::create_private};

/// The largest mark ever read back.
pub(super) const MAX_MARK_BYTES: u64 = 4096;
/// The line after a mark whose launch produced an Instance.
const RAN: &[u8] = b"ran\n";
/// The line after a mark whose launch was sent again over an attempt nothing could settle.
const UNSURE: &[u8] = b"unsure\n";

/// The resume a claimed Suspension is being launched for.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mark {
    pub(crate) operation_id: OperationId,
    pub(crate) instance_id: InstanceId,
    /// Whether the launch is known to have produced a running Instance. It is a line of its own
    /// after the mark, so writing it can never damage what it is added to.
    #[serde(skip)]
    pub(crate) ran: bool,
    /// Whether the same resume was sent again while nothing said what its earlier attempt had
    /// done. A record written by the repeat tells of the repeat alone, so from then on no record
    /// that says a launch never ran says it of this mark. A line of its own, as `ran` is.
    #[serde(skip)]
    pub(crate) unsure: bool,
}

impl Mark {
    pub(crate) fn of(request: &ResumeRequest) -> Self {
        Self {
            operation_id: request.operation_id.clone(),
            instance_id: request.instance_id.clone(),
            ran: false,
            unsure: false,
        }
    }

    /// Whether `request` repeats the resume this mark was written for.
    pub(crate) fn is_for(&self, request: &ResumeRequest) -> bool {
        self.operation_id == request.operation_id && self.instance_id == request.instance_id
    }
}

/// One Suspension, held by this caller alone until the value is dropped.
#[derive(Debug)]
pub(crate) struct Claim {
    pub(super) id: SuspensionId,
    pub(super) path: PathBuf,
    file: File,
}

impl Claim {
    /// Takes the claim kept at `path`, or refuses while anyone else holds it.
    pub(super) fn take(id: SuspensionId, path: PathBuf) -> Result<Self, SuspensionFailure> {
        let refused = |error: std::io::Error| SuspensionFailure::Store(error.to_string());
        create_private(path.parent().unwrap_or(&path)).map_err(refused)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(refused)?;
        let held = || {
            SuspensionFailure::Managed(ManagedFailure::Backend(
                BackendFailureKind::ResourceConflict,
            ))
        };
        match file.try_lock() {
            // A holder that destroyed the Suspension removed this name before it let go, so a
            // lock on what it had opened keeps nobody else out.
            Ok(()) if file.metadata().map_err(refused)?.nlink() == 0 => Err(held()),
            Ok(()) => Ok(Self { id, path, file }),
            Err(TryLockError::WouldBlock) => Err(held()),
            Err(TryLockError::Error(error)) => Err(refused(error)),
        }
    }

    /// The Suspension this caller holds.
    pub(crate) const fn id(&self) -> SuspensionId {
        self.id
    }

    /// The resume an earlier holder was launching, when it never said how that ended.
    ///
    /// A mark is synced whole before its launch begins, so one that does not read back belongs to
    /// a launch that never began.
    pub(crate) fn mark(&mut self) -> std::io::Result<Option<Mark>> {
        self.file.rewind()?;
        read_mark(&self.file)
    }

    /// Writes down the resume about to launch, durably.
    ///
    /// A mark that could not be is taken back: its launch does not begin, and left there it would
    /// say that one may have run.
    pub(crate) fn write(&mut self, mark: &Mark) -> std::io::Result<()> {
        let written = self.write_line(mark);
        if written.is_err() {
            let _ignored = self.clear();
        }
        written
    }

    fn write_line(&mut self, mark: &Mark) -> std::io::Result<()> {
        let mut bytes = serde_json::to_vec(mark)?;
        bytes.push(b'\n');
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.file.write_all(&bytes)?;
        self.file.sync_all()?;
        sync_directory(self.path.parent().unwrap_or(&self.path))
    }

    /// Notes, durably, that the marked launch produced an Instance.
    pub(crate) fn mark_ran(&mut self) -> std::io::Result<()> {
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(RAN)?;
        self.file.sync_all()
    }

    /// Notes, durably, that the marked resume is being sent again over an attempt of unknown end.
    pub(crate) fn mark_unsure(&mut self) -> std::io::Result<()> {
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(UNSURE)?;
        self.file.sync_all()
    }

    /// Notes that the marked launch left no Instance, so the Suspension may be resumed again.
    pub(crate) fn clear(&mut self) -> std::io::Result<()> {
        self.file.set_len(0)?;
        self.file.sync_all()
    }
}

impl Drop for Claim {
    /// Unlocks rather than only closing: a child being started right now still has a copy of the
    /// descriptor, and would keep the lock until its own `execve`.
    fn drop(&mut self) {
        let _ignored = self.file.unlock();
    }
}

/// Reads the mark in a claim's `file` from its start.
pub(super) fn read_mark(file: &File) -> std::io::Result<Option<Mark>> {
    let mut bytes = Vec::new();
    file.take(MAX_MARK_BYTES).read_to_end(&mut bytes)?;
    let mut lines = bytes.split_inclusive(|byte| *byte == b'\n');
    let mark = lines
        .next()
        .and_then(|line| line.strip_suffix(b"\n"))
        .and_then(|line| serde_json::from_slice::<Mark>(line).ok());
    let (mut ran, mut unsure) = (false, false);
    for line in lines {
        ran |= line == RAN;
        unsure |= line == UNSURE;
    }
    Ok(mark.map(|mark| Mark {
        ran,
        unsure,
        ..mark
    }))
}

/// A directory of decrypted or not yet sealed members, removed when this value is dropped.
#[derive(Debug)]
pub(crate) struct Plaintext {
    path: PathBuf,
    _lease: File,
}

impl Plaintext {
    /// Creates `path` empty and holds it, under the store's `gate` so no sweep sees it unheld.
    ///
    /// Answers `WouldBlock`, with nothing removed, while a living holder uses `path`.
    pub(super) fn create(gate: &Path, path: PathBuf) -> std::io::Result<Self> {
        let _gate = hold_gate(gate)?;
        if let Ok(existing) = File::open(&path) {
            existing.try_lock()?;
        }
        remove_tree(&path)?;
        create_private(&path)?;
        let lease = File::open(&path)?;
        lease.try_lock()?;
        Ok(Self {
            path,
            _lease: lease,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Plaintext {
    fn drop(&mut self) {
        let _ignored = fs::remove_dir_all(&self.path);
    }
}

/// Removes every plaintext directory in `parent` that no living process holds. One that cannot be
/// removed is named on the log and does not keep the others.
pub(super) fn remove_abandoned(gate: &Path, parent: &Path) -> std::io::Result<()> {
    let _gate = hold_gate(gate)?;
    for path in entries(parent)? {
        if File::open(&path).is_ok_and(|lease| lease.try_lock().is_ok())
            && let Err(error) = remove_tree(&path)
        {
            report(&path, &error);
        }
    }
    Ok(())
}

/// Names on the log what a sweep could not remove.
pub(super) fn report(path: &Path, error: &dyn std::fmt::Display) {
    eprintln!(
        "soma: suspension sweep of {}: {error}; it stays until a later one",
        path.display()
    );
}

/// The entries of `directory`, and none for a directory that does not exist.
pub(super) fn entries(directory: &Path) -> std::io::Result<Vec<PathBuf>> {
    match fs::read_dir(directory) {
        Ok(found) => found.map(|entry| entry.map(|entry| entry.path())).collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// Writes `bytes` at `path` so that a crash leaves the whole file or none of it.
pub(super) fn write_durably(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let staged = path.with_extension("tmp");
    let mut file = File::create(&staged)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&staged, path)?;
    sync_directory(path.parent().unwrap_or(path))
}

pub(super) fn sync_directory(directory: &Path) -> std::io::Result<()> {
    File::open(directory)?.sync_all()
}

pub(super) fn remove_tree(path: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn hold_gate(gate: &Path) -> std::io::Result<File> {
    create_private(gate.parent().unwrap_or(gate))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(gate)?;
    file.lock()?;
    Ok(file)
}
