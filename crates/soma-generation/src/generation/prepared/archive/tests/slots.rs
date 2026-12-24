//! Sparse maps that continue into extension blocks, as the bundle archive reader reads them back.

use std::{fs, io::Cursor};

use tar::{EntryType, GnuExtSparseHeader, Header};

use super::{blob_name, number};
use crate::generation::prepared::archive::extract_bundle_archive_safely;

const BLOCK: u64 = 512;
/// Data runs of the fragmented image below: a 5 GiB image with every second 64 KiB empty.
const RUNS: usize = 40_000;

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
fn a_fragmented_memory_image_is_accepted_with_its_store_blob() {
    // What GNU tar writes for a certified bundle: the image under `snapshot/`, which is stepped
    // over, and the same image as a blob, which is read back, here twice with an entry behind.
    let image = striped(RUNS, 0x5a);
    let mut archive = mapped_header("snapshot/memory", &image.map, image.content.len() as u64);
    archive.extend_from_slice(&image.stored);
    let mut names = Vec::new();
    for fill in [0x5a, 0x77] {
        let (hex, entry) = striped_blob(RUNS, fill);
        archive.extend(entry);
        names.push((hex, fill));
    }
    // A blob whose stored bytes do not end on a block: the reader steps over the padding.
    let odd = [vec![0_u8; 512], vec![0x33; 700]].concat();
    let odd_name = blob_name(&odd);
    archive.extend(mapped_header(
        &format!("store/v1/blobs/sha256/{odd_name}"),
        &[(BLOCK, 700)],
        odd.len() as u64,
    ));
    archive.extend_from_slice(&odd[512..]);
    archive.resize(archive.len().next_multiple_of(512), 0);
    append_id(&mut archive);

    let (stage, result) = extract(archive);
    result.expect("a fragmented image");
    let blobs = stage.path().join("store/v1/blobs/sha256");
    for (hex, fill) in names {
        let staged = fs::read(blobs.join(hex)).expect("staged");
        assert!(staged == striped(RUNS, fill).content, "fill {fill}");
    }
    assert_eq!(fs::read(blobs.join(odd_name)).expect("staged"), odd);
    // The entry behind the blobs is found where its header really starts.
    let id = fs::read(stage.path().join("generation.id")).expect("the next entry");
    assert_eq!(id, b"next");
}

#[test]
fn a_map_of_slots_without_bytes_costs_no_more_than_its_length() {
    // The shape a review used to hold a core for minutes: one block of data and then slot after
    // slot of no bytes at the same offset, which cost the archive 24 bytes each.
    let mut map = vec![(0, BLOCK)];
    map.resize(340_000, (BLOCK, 0));
    let archive = |hex: &str| {
        let mut archive = mapped_header(&format!("store/v1/blobs/sha256/{hex}"), &map, BLOCK);
        archive.extend_from_slice(&[0x5a; 512]);
        archive.resize(archive.len() + 1024, 0);
        archive
    };
    extract(archive(&blob_name(&[0x5a; 512])))
        .1
        .expect("the file its map describes");
    let detail = extract(archive(&"0".repeat(64)))
        .1
        .expect_err("mislabelled");
    assert!(detail.contains("digest"), "{detail}");
}

#[test]
fn a_read_back_entry_cut_short_is_refused() {
    let (_, mut archive) = striped_blob(40, 0x5a);
    archive.truncate(archive.len() - 700);
    let detail = extract(archive).1.expect_err("cut short");
    assert!(detail.contains("read failed"), "{detail}");
}

/// Ends the archive with a small entry whose place depends on everything in front of it.
fn append_id(archive: &mut Vec<u8>) {
    let mut header = Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o600);
    let mut builder = tar::Builder::new(archive);
    builder
        .append_data(&mut header, "generation.id", &b"next"[..])
        .expect("entry");
    builder.finish().expect("archive");
}

#[test]
fn a_long_name_in_front_of_a_sparse_entry_moves_where_its_map_starts() {
    let name = format!("snapshot/{}", "m".repeat(300));
    let mut long_name = Header::new_gnu();
    long_name.set_entry_type(EntryType::GNULongName);
    long_name.set_path("././@LongLink").expect("path");
    long_name.set_size(name.len() as u64 + 1);
    long_name.set_cksum();
    let mut archive = long_name.as_bytes().to_vec();
    archive.extend_from_slice(name.as_bytes());
    archive.resize(1024, 0);
    let file = striped(8_192, 0x5a);
    archive.extend(mapped_header(
        "snapshot/memory",
        &file.map,
        file.content.len() as u64,
    ));
    archive.extend_from_slice(&file.stored);
    append_id(&mut archive);

    let (stage, result) = extract(archive);
    result.expect("accepted");
    // The entry behind the stepped-over one is found where its header really starts.
    let staged = fs::read(stage.path().join("generation.id")).expect("the next entry");
    assert_eq!(staged, b"next");
    assert!(!stage.path().join("snapshot").exists());
}
