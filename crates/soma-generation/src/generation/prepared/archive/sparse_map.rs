//! What a GNU sparse entry stores and how many pieces its map cuts it into.
//!
//! The tar reader turns every map slot into one or two pieces and, when the entry is read back,
//! drops each finished piece from the front of a vector. Reading an entry back therefore costs
//! time that grows with the square of its slot count, so the count is bounded before any of the
//! entry is read, and a slot that maps no bytes, which costs the archive nothing to repeat, is
//! accepted only as the last one.

use std::io;

use tar::{GnuExtSparseHeader, GnuSparseHeader, Header};

use super::{PreparedPublishError, metered::Meter, verify_err};

/// Map slots one sparse entry that is read back may have.
///
/// GNU tar writes one slot for each run of data, so this is the number of data runs a staged
/// file may have in its archive. It was chosen and not measured against real bundles.
pub(super) const MAX_READ_BACK_SLOTS: usize = 2_048;
/// Map slots all sparse entries that are read back from one archive may have together.
const MAX_ARCHIVE_READ_BACK_SLOTS: usize = 32_768;
const BLOCK: usize = 512;

/// A sparse entry as its headers describe it.
pub(super) struct SparseEntry {
    /// The bytes the archive stores for the entry, which are the bytes the reader steps over.
    pub(super) stored: u64,
    /// The slots of its map that the tar reader turned into pieces.
    pub(super) slots: usize,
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
    let slots = meter
        .headers_from(entry.raw_file_position(), |extensions| {
            map_slots(entry.header(), extensions)
        })
        .ok_or_else(unaccounted)??;
    Ok(SparseEntry { stored, slots })
}

/// Counts the slots of a sparse map from the entry's header and its extension blocks.
///
/// The slots are decoded by the tar crate's own types, so a slot counts here exactly when the
/// reader made pieces of it, and `extensions` must be the blocks the reader took, no more and no
/// fewer.
fn map_slots(header: &Header, extensions: &[u8]) -> Result<usize, PreparedPublishError> {
    let gnu = header
        .as_gnu()
        .ok_or_else(|| verify_err("bundle archive entry is corrupt"))?;
    let mut map = Map::default();
    for slot in &gnu.sparse {
        map.take(slot)?;
    }
    let mut more = gnu.is_extended();
    let mut rest = extensions;
    while more {
        let (block, behind) = rest.split_first_chunk::<BLOCK>().ok_or_else(unaccounted)?;
        let mut extension = GnuExtSparseHeader::new();
        *extension.as_mut_bytes() = *block;
        for slot in extension.sparse() {
            map.take(slot)?;
        }
        more = extension.is_extended();
        rest = behind;
    }
    if rest.is_empty() {
        Ok(map.slots)
    } else {
        Err(unaccounted())
    }
}

#[derive(Default)]
struct Map {
    slots: usize,
    /// A slot of no bytes was seen, which only the last slot of a map may be.
    closed: bool,
}

impl Map {
    fn take(&mut self, slot: &GnuSparseHeader) -> Result<(), PreparedPublishError> {
        // The reader passes over a slot whose fields are blank, so it is no slot here either.
        if slot.is_empty() {
            return Ok(());
        }
        if self.closed {
            return Err(verify_err(
                "bundle archive sparse map continues behind a slot of no bytes",
            ));
        }
        let length = slot
            .length()
            .map_err(|_| verify_err("bundle archive entry is corrupt"))?;
        self.closed = length == 0;
        self.slots = self.slots.saturating_add(1);
        Ok(())
    }
}

fn unaccounted() -> PreparedPublishError {
    verify_err("bundle archive sparse map could not be accounted for")
}

/// The map slots of the sparse entries one archive has had read back so far.
#[derive(Default)]
pub(super) struct ReadBackSlots(usize);

impl ReadBackSlots {
    /// Charges one sparse entry before any of it is read back, so a refusal costs nothing.
    pub(super) fn charge(&mut self, entry: &SparseEntry) -> Result<(), PreparedPublishError> {
        if entry.slots > MAX_READ_BACK_SLOTS {
            return Err(verify_err(
                "bundle archive sparse entry maps more pieces than allowed",
            ));
        }
        self.0 = self
            .0
            .checked_add(entry.slots)
            .filter(|total| *total <= MAX_ARCHIVE_READ_BACK_SLOTS)
            .ok_or_else(|| {
                verify_err("bundle archive sparse entries map more pieces than allowed")
            })?;
        Ok(())
    }
}
