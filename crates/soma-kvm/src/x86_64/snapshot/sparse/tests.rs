use std::{io::Read as _, os::unix::fs::FileExt as _};

use super::{
    super::error::Artifact,
    blocks::{copy_sparse_blocks_file, copy_sparse_blocks_image, hash_sparse_blocks_file},
    linear::{copy_sparse_file, hash_sparse_file},
    zero_digests::{file_is_all_zero, zero_digest},
};
use crate::snapshot::{Hasher, SPARSE_BLOCK_BYTES, SparseBlockHasher};

#[test]
fn sparse_zero_file_with_trailing_zero_byte_is_detected_and_matches_hasher() {
    let file = tempfile::tempfile().expect("tempfile");
    let length = 8 * 1024 * 1024_u64;
    file.set_len(length).expect("set_len");
    assert!(file_is_all_zero(&file, length));

    file.write_all_at(&[0], length - 1).expect("tail zero");
    assert!(file_is_all_zero(&file, length));

    let mut expected = Hasher::new();
    let zeros = vec![0_u8; 1 << 20];
    for _ in 0..8 {
        expected.update(&zeros);
    }
    assert_eq!(zero_digest(length), expected.finish());
}

#[test]
fn sparse_file_with_nonzero_byte_is_rejected() {
    let file = tempfile::tempfile().expect("tempfile");
    let length = 8 * 1024 * 1024_u64;
    file.set_len(length).expect("set_len");
    file.write_all_at(&[1], 4 * 1024 * 1024).expect("write");
    assert!(!file_is_all_zero(&file, length));
}

#[test]
fn copy_and_hash_sparse_file_match_full_sha256_on_mixed_holes_and_data() {
    let mut src = tempfile::tempfile().expect("src");
    let mut dst = tempfile::tempfile().expect("dst");
    let length = 12 * 1024 * 1024_u64;
    src.set_len(length).expect("set_len");
    src.write_all_at(b"alpha-extent", 2 * 1024 * 1024 + 17)
        .expect("write 1");
    src.write_all_at(b"omega-extent", 9 * 1024 * 1024 + 4093)
        .expect("write 2");

    let copied_digest = copy_sparse_file(Artifact::Overlay, &src, &dst, length)
        .expect("copy")
        .expect("SEEK_DATA supported");
    assert_eq!(dst.metadata().expect("meta").len(), length);
    let hashed_digest = hash_sparse_file(Artifact::Overlay, &dst, length)
        .expect("hash")
        .expect("SEEK_DATA supported");
    assert_eq!(copied_digest, hashed_digest);

    let mut expected_bytes = Vec::new();
    std::io::Seek::rewind(&mut src).expect("rewind src");
    src.read_to_end(&mut expected_bytes).expect("read src");
    let mut actual_bytes = Vec::new();
    std::io::Seek::rewind(&mut dst).expect("rewind dst");
    dst.read_to_end(&mut actual_bytes).expect("read dst");
    assert_eq!(actual_bytes, expected_bytes);

    let mut naive = Hasher::new();
    naive.update(&expected_bytes);
    assert_eq!(copied_digest, naive.finish());
}

#[test]
fn sparse_block_copy_image_and_hash_match_streaming_hasher() {
    let mut src = tempfile::tempfile().expect("src");
    let mut dst_file = tempfile::tempfile().expect("dst file");
    let dst_img = tempfile::tempfile().expect("dst img");
    // Non-block-aligned length with two separate 4 KiB extents inside block 0,
    // a middle hole spanning several 64 KiB blocks, and a trailing partial block.
    let length = (SPARSE_BLOCK_BYTES * 5 + 13_579) as u64;
    src.set_len(length).expect("set_len");
    src.write_all_at(b"first-4k", 123).expect("w1");
    src.write_all_at(b"second-4k-same-block", 12_288)
        .expect("w2");
    src.write_all_at(b"far-extent", (SPARSE_BLOCK_BYTES * 3 + 77) as u64)
        .expect("w3");
    src.write_all_at(b"tail!", length - 5).expect("w4");

    let d_file = copy_sparse_blocks_file(Artifact::Overlay, &src, &dst_file, length)
        .expect("copy sparse blocks file");
    let d_hash = hash_sparse_blocks_file(Artifact::Overlay, &dst_file, length)
        .expect("hash sparse blocks file");
    assert_eq!(d_file, d_hash);
    assert_eq!(dst_file.metadata().expect("meta").len(), length);

    let mut full = Vec::new();
    std::io::Seek::rewind(&mut src).expect("rewind src");
    src.read_to_end(&mut full).expect("read src");
    let d_img = copy_sparse_blocks_image(Artifact::Memory, &dst_img, length, |off, buf| {
        let start = usize::try_from(off).unwrap();
        buf.copy_from_slice(&full[start..start + buf.len()]);
        Ok(())
    })
    .expect("copy sparse blocks image");
    assert_eq!(d_img, d_file);
    assert_eq!(
        hash_sparse_blocks_file(Artifact::Memory, &dst_img, length).expect("hash img"),
        d_file
    );

    let mut actual = Vec::new();
    std::io::Seek::rewind(&mut dst_file).expect("rewind dst");
    dst_file.read_to_end(&mut actual).expect("read dst");
    assert_eq!(actual, full);

    assert_eq!(SparseBlockHasher::of(&full), d_file);
}
