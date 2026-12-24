//! Sparse maps that continue into extension blocks, as the bundle archive reader bounds them.

use std::{fs, io::Cursor};

use tar::{EntryType, GnuExtSparseHeader, Header};

use super::{blob_name, number};
use crate::generation::prepared::archive::{
    extract_bundle_archive_safely, sparse_map::MAX_READ_BACK_SLOTS,
};

const BLOCK: u64 = 512;

/// The headers of one GNU sparse entry: its own header and as many extension blocks as `map`
/// needs behind the four slots the header holds.
fn mapped_header(path: &str, map: &[(u64, u64)], size: u64) -> Vec<u8> {
    let (first, rest) = map.split_at(map.len().min(4));
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::GNUSparse);
    header.set_path(path).expect("path");
    header.set_size(map.iter().map(|(_, length)| length).sum());
    header.set_mode(0o600);
    let gnu = header.as_gnu_mut().expect("gnu header");
    for (slot, (offset, length)) in gnu.sparse.iter_mut().zip(first) {
        number(&mut slot.offset, *offset);
        number(&mut slot.numbytes, *length);
    }
    gnu.set_is_extended(!rest.is_empty());
    number(&mut gnu.realsize, size);
    header.set_cksum();
    let mut bytes = header.as_bytes().to_vec();
    let mut blocks = rest.chunks(21).peekable();
    while let Some(block) = blocks.next() {
        let mut extension = GnuExtSparseHeader::new();
        for (slot, (offset, length)) in extension.sparse_mut().iter_mut().zip(block) {
            number(&mut slot.offset, *offset);
            number(&mut slot.numbytes, *length);
        }
        extension.set_is_extended(blocks.peek().is_some());
        bytes.extend_from_slice(extension.as_bytes());
    }
    bytes
}

/// A file of `runs` blocks of `fill`, each followed by a hole of one block except the last.
struct Striped {
    map: Vec<(u64, u64)>,
    stored: Vec<u8>,
    content: Vec<u8>,
}

fn striped(runs: usize, fill: u8) -> Striped {
    let map: Vec<(u64, u64)> = (0..runs as u64)
        .map(|run| (run * 2 * BLOCK, BLOCK))
        .collect();
    let mut content = vec![0_u8; runs * 1024 - 512];
    for stripe in content.chunks_mut(1024) {
        stripe[..512].fill(fill);
    }
    Striped {
        map,
        stored: vec![fill; runs * 512],
        content,
    }
}

/// One striped blob as an archive entry, named for its content, without the end of the archive.
fn striped_blob(runs: usize, fill: u8) -> (String, Vec<u8>) {
    let blob = striped(runs, fill);
    let hex = blob_name(&blob.content);
    let path = format!("store/v1/blobs/sha256/{hex}");
    let mut entry = mapped_header(&path, &blob.map, blob.content.len() as u64);
    entry.extend_from_slice(&blob.stored);
    (hex, entry)
}

fn extract(archive: Vec<u8>) -> (tempfile::TempDir, Result<(), String>) {
    let stage = tempfile::tempdir().expect("stage");
    let result = extract_bundle_archive_safely(Cursor::new(archive), stage.path())
        .map_err(|error| error.detail().to_owned());
    (stage, result)
}

#[test]
fn a_map_of_slots_without_bytes_is_refused_before_the_entry_is_read_back() {
    // The shape a review used to hold a core for minutes, there with 342,304 slots: one block of
    // data and then slot after slot of no bytes at the same offset, which cost the archive 24
    // bytes each. Read back, the entry would only be refused for its name afterwards.
    let mut map = vec![(0, BLOCK)];
    map.resize(40_000, (BLOCK, 0));
    let hex = "0".repeat(64);
    let mut archive = mapped_header(&format!("store/v1/blobs/sha256/{hex}"), &map, BLOCK);
    archive.extend_from_slice(&[0x5a; 512]);
    archive.resize(archive.len() + 1024, 0);
    let (stage, result) = extract(archive);
    let detail = result.expect_err("refused");
    assert!(detail.contains("slot of no bytes"), "{detail}");
    assert!(!stage.path().join("store").exists());

    // The same on a path that is stepped over: the rule does not depend on the entry being read.
    let mut archive = mapped_header("snapshot/memory", &map[..30], BLOCK);
    archive.extend_from_slice(&[0x5a; 512]);
    archive.resize(archive.len() + 1024, 0);
    let detail = extract(archive).1.expect_err("refused");
    assert!(detail.contains("slot of no bytes"), "{detail}");
}

#[test]
fn a_read_back_entry_may_map_only_so_many_pieces() {
    // A map that fills its extension blocks to the bound is read back as the file it describes.
    let (hex, mut archive) = striped_blob(MAX_READ_BACK_SLOTS, 0x5a);
    archive.resize(archive.len() + 1024, 0);
    let (stage, result) = extract(archive);
    result.expect("a map at the bound");
    let staged = fs::read(stage.path().join("store/v1/blobs/sha256").join(hex)).expect("staged");
    assert_eq!(staged, striped(MAX_READ_BACK_SLOTS, 0x5a).content);

    // One slot more is refused from the headers, with nothing staged.
    let (_, mut archive) = striped_blob(MAX_READ_BACK_SLOTS + 1, 0x5a);
    archive.resize(archive.len() + 1024, 0);
    let (stage, result) = extract(archive);
    let detail = result.expect_err("refused");
    assert!(detail.contains("sparse entry maps more pieces"), "{detail}");
    assert!(!stage.path().join("store").exists());
}

#[test]
fn read_back_entries_share_one_bound_on_their_maps() {
    // Sixteen entries at the entry bound use the whole archive bound; each is well formed and
    // staged, and the next entry is refused although alone it would be accepted.
    let mut archive = Vec::new();
    for fill in 1..=16 {
        archive.extend(striped_blob(MAX_READ_BACK_SLOTS, fill).1);
    }
    let (last, entry) = striped_blob(5, 0x77);
    archive.extend(entry);
    archive.resize(archive.len() + 1024, 0);
    let (stage, result) = extract(archive);
    let detail = result.expect_err("refused");
    assert!(
        detail.contains("sparse entries map more pieces"),
        "{detail}"
    );
    let blobs = stage.path().join("store/v1/blobs/sha256");
    assert_eq!(fs::read_dir(&blobs).expect("staged blobs").count(), 16);
    assert!(!blobs.join(last).exists());
}

#[test]
fn a_stepped_over_entry_may_map_more_pieces_than_one_that_is_read_back() {
    // A memory image under `snapshot/` is fragmented and never read back, so its map is bounded
    // only by the bytes it takes. A long name in front of it moves where its map starts.
    let name = format!("snapshot/{}", "m".repeat(300));
    let mut long_name = Header::new_gnu();
    long_name.set_entry_type(EntryType::GNULongName);
    long_name.set_path("././@LongLink").expect("path");
    long_name.set_size(name.len() as u64 + 1);
    long_name.set_cksum();
    let mut archive = long_name.as_bytes().to_vec();
    archive.extend_from_slice(name.as_bytes());
    archive.resize(1024, 0);
    let file = striped(4 * MAX_READ_BACK_SLOTS, 0x5a);
    archive.extend(mapped_header(
        "snapshot/memory",
        &file.map,
        file.content.len() as u64,
    ));
    archive.extend_from_slice(&file.stored);
    let mut header = Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o600);
    let mut builder = tar::Builder::new(&mut archive);
    builder
        .append_data(&mut header, "generation.id", &b"next"[..])
        .expect("entry");
    builder.finish().expect("archive");
    drop(builder);

    let (stage, result) = extract(archive);
    result.expect("accepted");
    // The entry behind the stepped-over one is found where its header really starts.
    let staged = fs::read(stage.path().join("generation.id")).expect("the next entry");
    assert_eq!(staged, b"next");
    assert!(!stage.path().join("snapshot").exists());
}
