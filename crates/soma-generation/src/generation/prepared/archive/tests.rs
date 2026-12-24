use std::{fs, io::Cursor, os::unix::fs::MetadataExt as _};

use sha2::{Digest as _, Sha256};
use tar::{EntryType, Header};

use super::extract_bundle_archive_safely;
use crate::generation::artifacts::Sha256Digest;

mod slots;

const DATA: [u8; 512] = [0x5a; 512];
const GIB: u64 = 1 << 30;

/// Writes the base-256 form, which unlike octal can hold more than 8 GiB.
fn number(field: &mut [u8; 12], value: u64) {
    field[0] = 0x80;
    field[4..].copy_from_slice(&value.to_be_bytes());
}

/// A tar of one sparse blob: a hole, 512 bytes of data, and a second hole up to `size`.
fn sparse_archive(hex: &str, data_offset: u64, size: u64) -> Vec<u8> {
    sparse_archive_at(&format!("store/v1/blobs/sha256/{hex}"), data_offset, size)
}

fn sparse_archive_at(path: &str, data_offset: u64, size: u64) -> Vec<u8> {
    let mut archive = sparse_header(path, 512, &[(data_offset, 512), (size, 0)], size);
    archive.extend_from_slice(&DATA);
    archive.resize(archive.len() + 1024, 0);
    archive
}

/// One GNU sparse header: the stored size its size field states, its map and its file size.
fn sparse_header(path: &str, stored: u64, map: &[(u64, u64)], size: u64) -> Vec<u8> {
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::GNUSparse);
    header.set_path(path).expect("path");
    header.set_size(stored);
    header.set_mode(0o600);
    let gnu = header.as_gnu_mut().expect("gnu header");
    for (block, (offset, length)) in gnu.sparse.iter_mut().zip(map) {
        number(&mut block.offset, *offset);
        number(&mut block.numbytes, *length);
    }
    number(&mut gnu.realsize, size);
    header.set_cksum();
    header.as_bytes().to_vec()
}

/// A PAX extended header saying the entry behind it stores nothing.
fn pax_size_zero() -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    builder
        .append_pax_extensions([("size", &b"0"[..])])
        .expect("extended header");
    builder.get_ref().clone()
}

/// An empty entry whose name alone is larger than the metadata one entry may bring.
fn long_named_entry() -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut header = Header::new_gnu();
    header.set_size(0);
    let name = format!("snapshot/{}", "n".repeat(9 * 1024 * 1024));
    builder
        .append_data(&mut header, name, std::io::empty())
        .expect("long name");
    builder.into_inner().expect("archive")
}

/// The name a blob of `content` must carry.
fn blob_name(content: &[u8]) -> String {
    let mut digest = [0_u8; 32];
    digest.copy_from_slice(Sha256::digest(content).as_ref());
    let name = Sha256Digest::from_bytes(digest).to_string();
    name.strip_prefix("sha256:")
        .expect("canonical hex")
        .to_owned()
}

#[test]
fn holes_a_sparse_entry_declares_take_no_disk_space() {
    let offset = 5 * 1024 * 1024 + 512;
    let size = 16 * 1024 * 1024;
    let mut content = vec![0_u8; size];
    content[offset..offset + DATA.len()].copy_from_slice(&DATA);
    let hex = &blob_name(&content);
    let blob =
        |stage: &tempfile::TempDir, hex: &str| stage.path().join("store/v1/blobs/sha256").join(hex);

    let stage = tempfile::tempdir().expect("stage");
    let archive = sparse_archive(hex, offset as u64, size as u64);
    extract_bundle_archive_safely(Cursor::new(archive), stage.path()).expect("sparse entry");
    let staged = blob(&stage, hex);
    assert_eq!(fs::read(&staged).expect("staged blob"), content);
    assert!(fs::metadata(&staged).expect("describe").blocks() * 512 <= 64 * 1024);

    // A mislabelled entry is found out only after it is staged, and still took no space.
    let stage = tempfile::tempdir().expect("stage");
    let wrong = "0".repeat(64);
    let archive = sparse_archive(&wrong, offset as u64, size as u64);
    let error = extract_bundle_archive_safely(Cursor::new(archive), stage.path())
        .expect_err("mislabelled entry");
    assert!(error.detail().contains("digest"), "{}", error.detail());
    let staged = fs::metadata(blob(&stage, &wrong)).expect("describe");
    assert!(staged.blocks() * 512 <= 64 * 1024);
}

#[test]
fn holes_are_bounded_across_the_archive() {
    let refusal = |archive: Vec<u8>| {
        let stage = tempfile::tempdir().expect("stage");
        extract_bundle_archive_safely(Cursor::new(archive), stage.path())
            .expect_err("refused")
            .detail()
            .to_owned()
    };
    // The refusal comes from the header, before any of the hole is read back.
    let alone = sparse_archive(&"0".repeat(64), 0, 65 * GIB);
    assert!(refusal(alone).contains("sparse holes"));
    // A well-formed first entry is staged; the budget it used then refuses a second entry
    // that would have fitted alone.
    let mut content = vec![0_u8; 1 << 20];
    content[..DATA.len()].copy_from_slice(&DATA);
    let first = sparse_archive(&blob_name(&content), 0, 1 << 20);
    let mut both = first[..first.len() - 1024].to_vec();
    both.extend(sparse_archive(&"1".repeat(64), 0, 64 * GIB));
    assert!(refusal(both).contains("sparse holes"));
}

#[test]
fn a_sparse_entry_on_a_skipped_path_is_stepped_over_without_being_expanded() {
    // A certified entry carries its sparse memory image under `snapshot/`. Its holes are far
    // past the hole bound, so the archive is accepted only if they are never read back.
    let memory = sparse_archive_at("snapshot/memory", 0, 200 * GIB);
    let mut archive = memory[..memory.len() - 1024].to_vec();
    let mut header = Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o600);
    let mut builder = tar::Builder::new(&mut archive);
    builder
        .append_data(&mut header, "generation.id", &b"next"[..])
        .expect("entry");
    builder.finish().expect("archive");
    drop(builder);

    let stage = tempfile::tempdir().expect("stage");
    extract_bundle_archive_safely(Cursor::new(archive), stage.path()).expect("accepted");
    // The entry behind the skipped one is found where its header really starts.
    let staged = fs::read(stage.path().join("generation.id")).expect("the next entry");
    assert_eq!(staged, b"next");
    assert!(!stage.path().join("snapshot").exists());
}

#[test]
fn a_size_record_cannot_understate_what_an_entry_stores() {
    let refusal = |parts: &[Vec<u8>]| {
        let stage = tempfile::tempdir().expect("stage");
        extract_bundle_archive_safely(Cursor::new(parts.concat()), stage.path())
            .expect_err("refused")
            .detail()
            .to_owned()
    };
    // The reader believes the record, so each entry below stores nothing and its header's size
    // field is a claim about bytes that are not there.
    // A skipped sparse entry claiming 1 GiB must not buy the next entry 1 GiB of metadata.
    let skipped = sparse_header("snapshot/memory", GIB, &[(GIB, 0)], GIB);
    let detail = refusal(&[pax_size_zero(), skipped, long_named_entry()]);
    assert!(detail.contains("extended headers"), "{detail}");
    // An ingested one must not pass 65 GiB of holes off as stored bytes, which are not charged
    // to the hole bound. Were it accepted, this would hash all of them before failing.
    let hollow = sparse_header(
        &format!("store/v1/blobs/sha256/{}", "0".repeat(64)),
        65 * GIB,
        &[(65 * GIB, 0)],
        65 * GIB,
    );
    let detail = refusal(&[pax_size_zero(), hollow, vec![0; 1024]]);
    assert!(detail.contains("extended headers"), "{detail}");
    // An ordinary entry is stepped over by the size the reader itself used, which is the record.
    let mut header = Header::new_gnu();
    header.set_path("snapshot/memory").expect("path");
    header.set_size(GIB);
    header.set_cksum();
    let plain = header.as_bytes().to_vec();
    let detail = refusal(&[pax_size_zero(), plain, long_named_entry()]);
    assert!(detail.contains("entry metadata"), "{detail}");
}
