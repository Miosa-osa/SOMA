//! The revision of the desired set: what a writer states to replace only the set it read.
//!
//! It is a digest of the set and not a counter, so it needs no place in the persisted file, it
//! means the same after a restart, and a set changed and changed back is the set that was read.

use sha2::{Digest as _, Sha256};

use crate::prewarm::{PrewarmError, Source, TargetStatus};

/// The revision of what the pool was asked to hold.
///
/// Only what a caller sets is covered: each target's reference, Generation, memory and count, the
/// unprimed spares, and whether the set was persisted. What is built or claimed is not, so the
/// revision holds still while the pool fills and drains.
pub(super) fn of(source: Source, spares: usize, targets: &[TargetStatus]) -> String {
    let mut targets: Vec<(&str, &str, u64, usize)> = targets
        .iter()
        .map(|target| {
            (
                target.reference.as_str(),
                target.generation_id.as_str(),
                target.memory_mib,
                target.target,
            )
        })
        .collect();
    targets.sort_unstable();
    digest(source, spares, &targets)
}

/// The digest itself, over a set already in its canonical order.
fn digest(source: Source, spares: usize, targets: &[(&str, &str, u64, usize)]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(match source {
        Source::Persisted => [1_u8],
        Source::EnvDefault => [0_u8],
    });
    hasher.update((spares as u64).to_le_bytes());
    for (reference, generation, memory_mib, count) in targets {
        // Each text is preceded by its length, so no two sets share one encoding.
        for text in [reference, generation] {
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        hasher.update(memory_mib.to_le_bytes());
        hasher.update((*count as u64).to_le_bytes());
    }
    hasher.finalize()[..16]
        .iter()
        .fold(String::with_capacity(32), |mut out, byte| {
            use std::fmt::Write as _;
            let _ignored = write!(out, "{byte:02x}");
            out
        })
}

/// Refuses a replacement whose writer read another set than the one held now.
pub(super) fn require(expected: Option<&str>, current: &str) -> Result<(), PrewarmError> {
    match expected {
        Some(expected) if expected != current => Err(PrewarmError::RevisionMismatch {
            current: current.to_owned(),
        }),
        _ => Ok(()),
    }
}
