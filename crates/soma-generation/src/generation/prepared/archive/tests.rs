use std::{fs, io::Cursor, os::unix::fs::MetadataExt as _};

use sha2::{Digest as _, Sha256};
use tar::{EntryType, Header};

use super::extract_bundle_archive_safely;
use crate::generation::artifacts::Sha256Digest;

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
    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::GNUSparse);
    header.set_path(path).expect("path");
    header.set_size(512);
    header.set_mode(0o600);
    let gnu = header.as_gnu_mut().expect("gnu header");
    number(&mut gnu.sparse[0].offset, data_offset);
    number(&mut gnu.sparse[0].numbytes, 512);
    number(&mut gnu.sparse[1].offset, size);
    number(&mut gnu.sparse[1].numbytes, 0);
    number(&mut gnu.realsize, size);
    header.set_cksum();
    let mut archive = header.as_bytes().to_vec();
    archive.extend_from_slice(&DATA);
    archive.resize(archive.len() + 1024, 0);
    archive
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
