#![no_main]

//! Publishes hostile bundle archive bytes through the prepared publish path.
//!
//! No input is a certified Generation, so every publish must be refused, and
//! refused quickly: the run that drives this target gives one input a few
//! seconds, which a sparse map read back in the square of its slots overruns.
//!
//! Random bytes rarely carry a valid header checksum, so each input is
//! published as given and again laid out as one GNU sparse entry whose map
//! repeats the slots the input describes, far past what the input itself
//! could hold and up to what the reader's bound on entry metadata lets in.

use std::{fs, path::PathBuf, sync::OnceLock};

use libfuzzer_sys::fuzz_target;
use soma_generation::{PreparedBundleSource, publish_prepared_bundle};
use tar::{EntryType, GnuExtSparseHeader, GnuSparseHeader, Header};

const REFERENCE: &str = "custom/fuzz:v1";
/// Slots one laid-out map may have, just under what the metadata bound of an entry admits.
const MAX_SLOTS: usize = 340_000;
/// Bytes one laid-out file may span, which keeps an accepted entry quick to hash.
const MAX_SPAN: u64 = 32 * 1024 * 1024;
const PATHS: [&str; 4] = [
    "store/v1/blobs/sha256/0000000000000000000000000000000000000000000000000000000000000000",
    "snapshot/memory",
    "generation.id",
    "candidate.somacan",
];

fuzz_target!(|input: &[u8]| {
    refused(input);
    if let Some(archive) = sparse_archive(input) {
        refused(&archive);
    }
});

fn refused(archive: &[u8]) {
    static STORE: OnceLock<PathBuf> = OnceLock::new();
    let store = STORE.get_or_init(|| {
        let store = std::env::temp_dir().join(format!("soma-fuzz-bundle-{}", std::process::id()));
        fs::create_dir_all(&store).expect("store root");
        store
    });
    let source = PreparedBundleSource::ArchiveBytes(archive);
    assert!(publish_prepared_bundle(store, REFERENCE, None, &source).is_err());
}

/// Lays the input out as one sparse entry followed by the end of the archive.
///
/// The first byte picks the path and whether the map ends in a slot of no
/// bytes, the next two say how often the slots are repeated, and every two
/// bytes behind them are one slot: the hole in front of it and its length,
/// each in units of 256 bytes so that most, but not all, are block aligned.
fn sparse_archive(input: &[u8]) -> Option<Vec<u8>> {
    let (&[selector, repeat_low, repeat_high], slots) = input.split_first_chunk::<3>()?;
    let repeats = usize::from(u16::from_le_bytes([repeat_low, repeat_high]));
    let mut map = Vec::new();
    let mut end = 0_u64;
    let mut stored = 0_u64;
    'map: for _ in 0..=repeats {
        for [hole, length] in slots.as_chunks::<2>().0 {
            let offset = end + u64::from(*hole) * 256;
            let length = u64::from(*length) * 256;
            if map.len() == MAX_SLOTS || offset + length > MAX_SPAN {
                break 'map;
            }
            map.push((offset, length));
            end = offset + length;
            stored += length;
        }
    }
    if selector & 0x80 != 0 {
        map.push((end, 0));
    }

    let (first, rest) = map.split_at(map.len().min(4));
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::GNUSparse);
    header
        .set_path(PATHS[usize::from(selector) % PATHS.len()])
        .ok()?;
    header.set_size(stored);
    header.set_mode(0o600);
    let gnu = header.as_gnu_mut()?;
    fill(&mut gnu.sparse, first);
    gnu.set_is_extended(!rest.is_empty());
    number(&mut gnu.realsize, end);
    header.set_cksum();
    let mut archive = header.as_bytes().to_vec();
    let mut blocks = rest.chunks(21).peekable();
    while let Some(block) = blocks.next() {
        let mut extension = GnuExtSparseHeader::new();
        fill(extension.sparse_mut(), block);
        extension.set_is_extended(blocks.peek().is_some());
        archive.extend_from_slice(extension.as_bytes());
    }
    let body = usize::try_from(stored.next_multiple_of(512)).ok()?;
    archive.resize(archive.len() + body + 1024, selector);
    let tail = archive.len() - 1024;
    archive[tail..].fill(0);
    Some(archive)
}

fn fill(slots: &mut [GnuSparseHeader], map: &[(u64, u64)]) {
    for (slot, (offset, length)) in slots.iter_mut().zip(map) {
        number(&mut slot.offset, *offset);
        number(&mut slot.numbytes, *length);
    }
}

/// Writes the base-256 form, which the reader takes for any value.
fn number(field: &mut [u8; 12], value: u64) {
    field[0] = 0x80;
    field[4..].copy_from_slice(&value.to_be_bytes());
}
