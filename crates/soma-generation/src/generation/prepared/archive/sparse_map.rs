//! What a GNU sparse entry stores, where its map puts it, and the entry read back in one pass.
//!
//! The tar reader turns every map slot into one or two pieces and, when the entry is read back,
//! drops each finished piece from the front of a vector. Reading an entry back that way costs
//! time that grows with the square of its slot count, and a fragmented memory image has tens of
//! thousands of slots. The tar reader therefore only validates the map; the map is decoded again
//! here and the entry is read back from it in time linear in its slots and bytes.

use std::{cell::RefCell, io};

use tar::{GnuExtSparseHeader, GnuSparseHeader, Header};

use super::{
    PreparedPublishError,
    metered::{BodyReader, Meter},
    verify_err,
};

const BLOCK: usize = 512;

/// One run of data: where it lies in the file and how long it is.
struct Run {
    offset: u64,
    length: u64,
}

/// A sparse entry as its headers describe it.
pub(super) struct SparseEntry {
    /// The bytes the archive stores for the entry, which are the bytes the reader steps over.
    pub(super) stored: u64,
    /// The data runs of its map, in the order they are stored.
    runs: Vec<Run>,
}

/// Reads the stored size and the map of the sparse `entry` the reader has just opened.
///
/// The reader takes the stored size from a PAX `size` record when the entry has one and from
/// the header field otherwise, and refuses an entry whose data blocks do not add up to it. A
/// sparse entry with extended headers is refused here, so the header field is the count the
/// reader used: a record saying less would widen the next metadata allowance by bytes that are
/// never stepped over, and leave the entry's holes uncharged.
pub(super) fn describe(
    entry: &mut tar::Entry<'_, impl io::Read>,
    meter: &Meter,
) -> Result<SparseEntry, PreparedPublishError> {
    let extended = entry
        .pax_extensions()
        .map_err(|_| verify_err("bundle archive entry is corrupt"))?
        .is_some();
    if extended {
        return Err(verify_err(
            "bundle archive sparse entry carries extended headers",
        ));
    }
    let stored = entry
        .header()
        .entry_size()
        .map_err(|_| verify_err("bundle archive entry is corrupt"))?;
    // The map's extension blocks start where the entry's own header ends, and the reader has
    // taken nothing behind them yet.
    let runs = meter
        .headers_from(entry.raw_file_position(), |extensions| {
            map_runs(entry.header(), extensions)
        })
        .ok_or_else(unaccounted)??;
    Ok(SparseEntry { stored, runs })
}

/// Decodes the runs of a sparse map from the entry's header and its extension blocks.
///
/// The slots are decoded by the tar crate's own types, so a slot is a run here exactly when the
/// reader made pieces of it, and `extensions` must be the blocks the reader took, no more and no
/// fewer.
fn map_runs(header: &Header, extensions: &[u8]) -> Result<Vec<Run>, PreparedPublishError> {
    let gnu = header
        .as_gnu()
        .ok_or_else(|| verify_err("bundle archive entry is corrupt"))?;
    let mut runs = Vec::new();
    for slot in &gnu.sparse {
        take(&mut runs, slot)?;
    }
    let mut more = gnu.is_extended();
    let mut rest = extensions;
    while more {
        let (block, behind) = rest.split_first_chunk::<BLOCK>().ok_or_else(unaccounted)?;
        let mut extension = GnuExtSparseHeader::new();
        *extension.as_mut_bytes() = *block;
        for slot in extension.sparse() {
            take(&mut runs, slot)?;
        }
        more = extension.is_extended();
        rest = behind;
    }
    if rest.is_empty() {
        Ok(runs)
    } else {
        Err(unaccounted())
    }
}

fn take(runs: &mut Vec<Run>, slot: &GnuSparseHeader) -> Result<(), PreparedPublishError> {
    // The reader passes over a slot whose fields are blank, so it is no slot here either.
    if slot.is_empty() {
        return Ok(());
    }
    let corrupt = |_| verify_err("bundle archive entry is corrupt");
    runs.push(Run {
        offset: slot.offset().map_err(corrupt)?,
        length: slot.length().map_err(corrupt)?,
    });
    Ok(())
}

fn unaccounted() -> PreparedPublishError {
    verify_err("bundle archive sparse map could not be accounted for")
}

/// Reads a sparse entry back as the whole file, taking its stored bytes straight from the stream.
///
/// The tar reader has already refused a map that is out of order, overlaps, does not end at the
/// file's size, or does not add up to the stored size. Every one of those is still safe here: a
/// run that starts behind the position leaves no hole, and the meter's allowance ends the read
/// at the stored size.
pub(super) struct SparseReader<'a, R> {
    runs: std::vec::IntoIter<Run>,
    body: BodyReader<'a, R>,
    /// Where the next byte handed out lies in the file.
    position: u64,
    /// Bytes left of the hole in front of the current run, and then of the run itself.
    hole: u64,
    data: u64,
}

impl<'a, R> SparseReader<'a, R> {
    pub(super) fn new(entry: SparseEntry, stream: &'a RefCell<R>, meter: &'a Meter) -> Self {
        Self {
            runs: entry.runs.into_iter(),
            body: BodyReader {
                inner: stream,
                meter,
            },
            position: 0,
            hole: 0,
            data: 0,
        }
    }
}

impl<R: io::Read> io::Read for SparseReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.hole == 0 && self.data == 0 {
            let Some(run) = self.runs.next() else {
                return Ok(0);
            };
            self.hole = run.offset.saturating_sub(self.position);
            self.data = run.length;
        }
        let left = if self.hole > 0 { self.hole } else { self.data };
        let length = usize::try_from(left)
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let count = if self.hole > 0 {
            buffer[..length].fill(0);
            length
        } else {
            self.body.read(&mut buffer[..length])?
        };
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let handed = u64::try_from(count).unwrap_or(u64::MAX);
        let side = if self.hole > 0 {
            &mut self.hole
        } else {
            &mut self.data
        };
        *side = side.saturating_sub(handed);
        self.position = self.position.saturating_add(handed);
        Ok(count)
    }
}
