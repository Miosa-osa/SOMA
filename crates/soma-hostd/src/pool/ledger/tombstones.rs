//! The identities of retired operations, kept after the records that answered for them are gone.
//!
//! Retiring a claim frees its records but not its operation identity: without this a late replay
//! would look like a new operation and be granted a second worker.
//! The file is an append-only run of sixteen-byte identities, so it is the one part of the ledger
//! that grows with every operation the host has ever retired.

use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use super::files::sync_directory;
use crate::OperationId;

const TOMBSTONE_FILE: &str = "operations.retired";
const ID_LEN: usize = 16;

#[derive(Debug)]
pub(super) struct Tombstones {
    path: PathBuf,
    operations: BTreeSet<OperationId>,
    /// The bytes known to be whole; the next append starts here whatever a failed one left.
    len: u64,
}

impl Tombstones {
    /// Loads every retired identity.
    ///
    /// An incomplete identity at the end belongs to an append that never returned, so the
    /// records of its operation were not retired and still answer for it.
    pub(super) fn load(root: &Path) -> io::Result<Self> {
        let path = root.join(TOMBSTONE_FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        let (whole, torn) = bytes.as_chunks::<ID_LEN>();
        Ok(Self {
            path,
            operations: whole
                .iter()
                .filter_map(|id| OperationId::new(*id).ok())
                .collect(),
            len: (bytes.len() - torn.len()) as u64,
        })
    }

    pub(super) fn contains(&self, operation: OperationId) -> bool {
        self.operations.contains(&operation)
    }

    /// Records durably that `operations` were used, before anything that answers for them goes.
    pub(super) fn bury(&mut self, root: &Path, operations: &[OperationId]) -> io::Result<()> {
        let fresh: BTreeSet<OperationId> = operations
            .iter()
            .copied()
            .filter(|operation| !self.contains(*operation))
            .collect();
        if fresh.is_empty() {
            return Ok(());
        }
        let bytes: Vec<u8> = fresh.iter().flat_map(|id| *id.as_bytes()).collect();
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.path)?;
        file.set_len(self.len)?;
        file.seek(SeekFrom::Start(self.len))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        sync_directory(root)?;
        self.len += bytes.len() as u64;
        self.operations.extend(fresh);
        Ok(())
    }
}
