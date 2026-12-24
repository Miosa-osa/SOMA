//! The durable ownership ledger.
//!
//! Every record is one create-exclusive file named by bundle identity and cleanup generation.
//! Content is written to a private temporary file, synced, and then hard-linked into its
//! final name, so a record is either absent or complete and durable.
//! Records are never rewritten; release appends a second record kind beside the assignment,
//! and a publishing assignment has a third beside it naming the host ports it resolved.
//! The ledger is append-only for everything unreleased. A released pair is kept for a retention
//! period, so a replayed release is still answered from it, and is then removed by `prune`.
//! Removal takes the assignment before its release marker, and every reader tests the marker
//! before it reads the assignment, so a pair being removed is never seen as unreleased.

use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use crate::{BundleId, CleanupGeneration, Error, Step};

mod names;
mod ports;
mod prune;
mod record;
mod survey;
#[cfg(unix)]
mod sync;

#[cfg(test)]
pub(crate) use record::tests::record as test_record;
pub use record::{AssignmentRecord, MAX_RECORD};

/// The result of recording one assignment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordOutcome {
    /// The record was durably created now.
    Recorded,
    /// An identical assignment already existed; nothing was written.
    Replayed,
}

/// The result of recording one release.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReleaseOutcome {
    /// The release record was durably created now, by this call.
    Recorded,
    /// A release record already existed; nothing was written.
    AlreadyPresent,
}

/// One assignment together with its release state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LedgerEntry {
    /// The durable assignment.
    pub record: AssignmentRecord,
    /// Whether a release record exists for the same bundle and generation.
    pub released: bool,
}

/// One ledger directory.
#[derive(Debug)]
pub struct Ledger {
    root: PathBuf,
    #[cfg(unix)]
    sync: sync::DirectorySync,
    /// Every record name, so a new bundle's short name is checked without listing the directory.
    names: names::Names,
    /// The ports every publishing assignment holds, so a claim is checked without reading them.
    recorded: ports::Recorded,
}

impl Ledger {
    /// Opens or creates the ledger directory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Kernel`] at [`Step::LedgerOpen`] when the directory cannot be created.
    pub fn open(root: &Path) -> Result<Self, Error> {
        fs::create_dir_all(root).map_err(|error| Error::io(Step::LedgerOpen, &error))?;
        Ok(Self {
            root: root.to_path_buf(),
            #[cfg(unix)]
            sync: sync::DirectorySync::default(),
            names: names::Names::default(),
            recorded: ports::Recorded::default(),
        })
    }

    /// Records one assignment exactly once per bundle and generation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LedgerConflict`] when a different operation owns the slot,
    /// [`Error::ReplayMismatch`] when the same operation replays a changed intent, and
    /// [`Error::LedgerCorrupt`] when the existing record cannot be verified.
    pub fn record_assignment(&self, record: &AssignmentRecord) -> Result<RecordOutcome, Error> {
        let path = self.path(record.bundle, record.generation, "assigned");
        match self.publish(&path, &record.encode()) {
            Ok(()) => Ok(RecordOutcome::Recorded),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let existing = read_record(&path)?.ok_or(Error::LedgerConflict)?;
                if existing.replays(record) {
                    Ok(RecordOutcome::Replayed)
                } else if existing.operation == record.operation {
                    Err(Error::ReplayMismatch)
                } else {
                    Err(Error::LedgerConflict)
                }
            }
            Err(error) => Err(Error::io(Step::LedgerWrite, &error)),
        }
    }

    /// Records the release of one assignment; a repeated release writes nothing and says so.
    ///
    /// Exactly one call per assignment answers [`ReleaseOutcome::Recorded`], and that call is
    /// the one release that may hand the bundle's lease and zone to another bundle.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotAssigned`] when no assignment exists, or [`Error::Kernel`] at
    /// [`Step::LedgerWrite`] when the record cannot be written or made durable.
    pub fn record_release(
        &self,
        bundle: BundleId,
        generation: CleanupGeneration,
    ) -> Result<ReleaseOutcome, Error> {
        if !self.path(bundle, generation, "assigned").exists() {
            return Err(Error::NotAssigned);
        }
        let path = self.path(bundle, generation, "released");
        match self.publish(&path, b"released\n") {
            Ok(()) => Ok(ReleaseOutcome::Recorded),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // The call that linked it may have failed to make it durable.
                self.sync()?;
                Ok(ReleaseOutcome::AlreadyPresent)
            }
            Err(error) => Err(Error::io(Step::LedgerWrite, &error)),
        }
    }

    /// Makes every record linked so far durable.
    pub(crate) fn sync(&self) -> Result<(), Error> {
        self.commit()
            .map_err(|error| Error::io(Step::LedgerWrite, &error))
    }

    #[cfg(unix)]
    fn commit(&self) -> io::Result<()> {
        self.sync.commit(&self.root)
    }

    #[cfg(not(unix))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn commit(&self) -> io::Result<()> {
        Ok(())
    }

    /// Looks up one bundle and generation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotAssigned`] when absent or [`Error::LedgerCorrupt`] when unreadable.
    pub fn lookup(
        &self,
        bundle: BundleId,
        generation: CleanupGeneration,
    ) -> Result<LedgerEntry, Error> {
        // The release marker is tested before the assignment is read. Pruning removes the
        // assignment first and the marker last, so a pair being pruned is seen as released or
        // as gone, never as an assignment that is still live.
        let released = self.path(bundle, generation, "released").exists();
        let record =
            read_record(&self.path(bundle, generation, "assigned"))?.ok_or(Error::NotAssigned)?;
        Ok(LedgerEntry { record, released })
    }

    /// Lists every assignment, sorted by file name; a corrupt record fails the listing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Kernel`] at [`Step::LedgerRead`] or [`Error::LedgerCorrupt`].
    pub fn entries(&self) -> Result<Vec<LedgerEntry>, Error> {
        let mut entries = Vec::new();
        for stem in self.stems()? {
            // The marker is tested first, as in `lookup`, and a pair pruned between the
            // listing and the read is simply no longer an entry.
            let released = self.root.join(format!("{stem}.released")).exists();
            if let Some(record) = read_record(&self.root.join(format!("{stem}.assigned")))? {
                entries.push(LedgerEntry { record, released });
            }
        }
        Ok(entries)
    }

    /// The file stems of every assignment record, sorted.
    fn stems(&self) -> Result<Vec<String>, Error> {
        let mut names = Vec::new();
        for entry in
            fs::read_dir(&self.root).map_err(|error| Error::io(Step::LedgerRead, &error))?
        {
            let entry = entry.map_err(|error| Error::io(Step::LedgerRead, &error))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // A name with a leading dot is a write that never became a record.
            if name.starts_with('.') {
                continue;
            }
            if let Some(stem) = name.strip_suffix(".assigned") {
                names.push(stem.to_owned());
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    fn path(&self, bundle: BundleId, generation: CleanupGeneration, kind: &str) -> PathBuf {
        let stem = stem(bundle, generation);
        self.root.join(format!("{stem}.{kind}"))
    }

    fn publish(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let mut attempt = 0_u32;
        let (temp, written) = loop {
            let temp = self
                .root
                .join(format!(".tmp-{}-{attempt}-{name}", std::process::id()));
            match write_temp(&temp, bytes) {
                // A file a broker that was killed left under this process id. It says nothing
                // about the record, so another name is written instead.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
                written => break (temp, written),
            }
        };
        let result = written.and_then(|()| fs::hard_link(&temp, path));
        let _ = fs::remove_file(&temp);
        result?;
        // The record exists from here on, whether or not the directory sync below succeeds.
        self.names.created(path);
        self.recorded.created(path);
        self.commit()
    }
}

/// The name every file of one assignment begins with.
fn stem(bundle: BundleId, generation: CleanupGeneration) -> String {
    let hex = bundle
        .as_bytes()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
    format!("{hex}-{:08x}", generation.get())
}

fn write_temp(temp: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(temp)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Reads one assignment record; `None` when the file is not there. One that names another bundle or
/// generation than its file does is damaged.
fn read_record(path: &Path) -> Result<Option<AssignmentRecord>, Error> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(Step::LedgerRead, &error)),
    };
    let mut bytes = Vec::with_capacity(MAX_RECORD);
    Read::by_ref(&mut file)
        .take(MAX_RECORD as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| Error::io(Step::LedgerRead, &error))?;
    let record = AssignmentRecord::decode(&bytes)?;
    if path.file_stem() != Some(stem(record.bundle, record.generation).as_ref()) {
        return Err(Error::LedgerCorrupt);
    }
    Ok(Some(record))
}

#[cfg(test)]
mod tests;
