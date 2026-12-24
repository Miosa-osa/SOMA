//! The output of a streaming command that its owner has not taken yet.
//!
//! The machine's thread must not wait for the owner: the exchange with the guest has a deadline
//! of its own, and a reader that is slow would cost the sandbox. So what the owner has not taken
//! is held here, and it is held as bytes and not as one message a chunk, because a guest that
//! writes one byte at a time would otherwise cost many times the output its command is allowed.

use std::sync::{Mutex, MutexGuard, PoisonError};

use soma_guest::{MAX_OUTPUT_CHUNK_BYTES, OutputSource};

/// Output in the order it arrived. Its bytes are bounded by the command's output allowance, which
/// the exchange checks before a chunk gets here.
#[derive(Default)]
pub struct Untaken(Mutex<Pending>);

/// The bytes, and whose they are: one run for as long as the same stream keeps writing.
#[derive(Default)]
struct Pending {
    bytes: Vec<u8>,
    runs: Vec<(OutputSource, u32)>,
}

impl Untaken {
    /// Adds one chunk, and says whether nothing was waiting, so that the owner has to be told.
    pub fn push(&self, source: OutputSource, bytes: &[u8]) -> bool {
        let mut pending = self.lock();
        let first = pending.runs.is_empty();
        let Ok(length) = u32::try_from(bytes.len()) else {
            unreachable!("a chunk has at most {MAX_OUTPUT_CHUNK_BYTES} bytes");
        };
        pending.bytes.extend_from_slice(bytes);
        if let Some((last, run)) = pending.runs.last_mut()
            && *last == source
            && let Some(longer) = run.checked_add(length)
        {
            *run = longer;
        } else {
            pending.runs.push((source, length));
        }
        first
    }

    /// Takes everything that waits and hands it on in pieces no longer than a guest's chunk.
    ///
    /// What arrives meanwhile is not waited for: its [`Self::push`] says that the owner must be
    /// told again.
    pub fn take(&self, mut on_output: impl FnMut(OutputSource, &[u8])) {
        let Pending { bytes, runs } = std::mem::take(&mut *self.lock());
        let mut rest = bytes.as_slice();
        for (source, length) in runs {
            let (run, after) = rest.split_at(length as usize);
            rest = after;
            for piece in run.chunks(MAX_OUTPUT_CHUNK_BYTES) {
                on_output(source, piece);
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Pending> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each byte was a message of its own, about 72 bytes, until the owner took it.
    #[test]
    fn unread_output_is_one_notice_and_keeps_its_order() {
        let untaken = Untaken::default();
        let mut notices = 0;
        for _ in 0..10_000 {
            notices += u32::from(untaken.push(OutputSource::Stdout, b"o"));
        }
        for source in [OutputSource::Stderr, OutputSource::Stdout] {
            notices += u32::from(untaken.push(source, b"e"));
        }
        assert_eq!(notices, 1);
        assert_eq!(untaken.lock().runs.len(), 3);

        let mut taken = Vec::new();
        untaken.take(|source, bytes| taken.push((source, bytes.len())));
        assert_eq!(
            taken,
            [
                (OutputSource::Stdout, 4096),
                (OutputSource::Stdout, 4096),
                (OutputSource::Stdout, 10_000 - 2 * 4096),
                (OutputSource::Stderr, 1),
                (OutputSource::Stdout, 1),
            ]
        );
        assert!(untaken.push(OutputSource::Stdout, b"o"), "told again");
    }
}
