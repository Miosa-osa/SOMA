//! The operations a store was asked for last, so that one asked again cannot change its meaning.

use std::collections::VecDeque;

use super::{DirectoryVolumes, VolumeError};
use crate::{OperationId, RequestFingerprint};

/// How many operations a store remembers, so that its memory of them does not grow with its age.
///
/// A caller repeats an operation within minutes. One that is forgotten is judged by the volume's
/// sidecar alone, as every operation is after a restart.
pub(super) const KEPT: usize = 4096;

/// The last [`KEPT`] operations, oldest first.
#[derive(Default)]
pub(super) struct Recent(VecDeque<(OperationId, RequestFingerprint)>);

impl DirectoryVolumes {
    /// Rejects a replay that presents a changed intent under an operation asked for recently.
    pub(super) fn check_operation(
        &self,
        operation: OperationId,
        fingerprint: RequestFingerprint,
    ) -> Result<(), VolumeError> {
        let mut recent = self
            .operations
            .lock()
            .map_err(|_| VolumeError::Ledger("operation lock"))?;
        let seen = recent.0.iter().find(|(seen, _)| *seen == operation);
        match seen {
            Some((_, seen)) if *seen != fingerprint => Err(VolumeError::ChangedIntent),
            Some(_) => Ok(()),
            None => {
                if recent.0.len() == KEPT {
                    recent.0.pop_front();
                }
                recent.0.push_back((operation, fingerprint));
                Ok(())
            }
        }
    }
}
