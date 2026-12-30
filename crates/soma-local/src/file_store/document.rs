//! What one revision file holds: the record, and before it, for a record that is also kept on
//! permanent disk, where that copy is.
//!
//! The mark is what stops a build that does not know of the copy. Such a build reads the file as
//! a damaged record and refuses to restore, start or destroy the Instance, where it would
//! otherwise run it and leave behind a copy that says it is still stopped (ADR 0120).

use std::path::{Path, PathBuf};

use soma::{MAX_STATE_RECORD_BYTES, StateRecord, StateStoreFailure};

use super::failure::corrupt;

const MARK: &[u8] = b"soma-kept-record 1 ";
/// The longest mark: its fixed part, a path of the longest length Linux takes, and the newline.
const MAX_MARK_BYTES: usize = MARK.len() + 4_096 + 1;
pub(super) const MAX_DOCUMENT_BYTES: usize = MAX_MARK_BYTES + MAX_STATE_RECORD_BYTES;

pub(super) struct Document {
    pub(super) record: StateRecord,
    /// The copy of this record on permanent disk.
    pub(super) kept_at: Option<PathBuf>,
}

impl Document {
    /// Whether `path` can be named by a mark.
    pub(super) fn can_name(path: &Path) -> bool {
        path.is_absolute()
            && path
                .to_str()
                .is_some_and(|text| text.len() <= 4_096 && !text.contains('\n'))
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.record.as_bytes().len());
        if let Some(path) = self.kept_at.as_ref().and_then(|path| path.to_str()) {
            bytes.extend_from_slice(MARK);
            bytes.extend_from_slice(path.as_bytes());
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(self.record.as_bytes());
        bytes
    }

    pub(super) fn decode(mut bytes: Vec<u8>) -> Result<Self, StateStoreFailure> {
        let mut kept_at = None;
        if let Some(marked) = bytes.strip_prefix(MARK) {
            let end = marked
                .iter()
                .position(|byte| *byte == b'\n')
                .ok_or_else(corrupt)?;
            let path = std::str::from_utf8(&marked[..end]).map_err(|_| corrupt())?;
            let path = PathBuf::from(path);
            if !Self::can_name(&path) {
                return Err(corrupt());
            }
            kept_at = Some(path);
            bytes.drain(..=MARK.len() + end);
        }
        let record = StateRecord::from_bytes(bytes).map_err(|_| corrupt())?;
        Ok(Self { record, kept_at })
    }
}
