use std::{
    fs::{self, File, OpenOptions},
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::Path,
};

use sha2::{Digest as _, Sha256};

use super::{BAD_SNAPSHOT, Staging, VOLUME_FILE, clone_sparse};

const TEST_SPARSE_BLOCK_BYTES: usize = 64 * 1024;
const TEST_SPARSE_DOMAIN_PREFIX: &[u8] = b"soma.sparse.sha256.v1\0";

/// Computes the canonical `SOMACKP` v2 64 KiB sparse-block SHA-256 digest directly
/// from the specification (identical to `soma_kvm::snapshot::SparseBlockHasher::of`).
fn sparse_block_digest_v2(bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(TEST_SPARSE_DOMAIN_PREFIX);
    hash.update((bytes.len() as u64).to_le_bytes());
    for (index, block) in bytes.chunks(TEST_SPARSE_BLOCK_BYTES).enumerate() {
        if block.iter().any(|&byte| byte != 0) {
            let offset = (index * TEST_SPARSE_BLOCK_BYTES) as u64;
            let span = u32::try_from(block.len()).unwrap();
            hash.update(offset.to_le_bytes());
            hash.update(span.to_le_bytes());
            hash.update(block);
        }
    }
    hash.finalize().into()
}

fn write_private_source(path: &Path, bytes: &[u8]) -> File {
    let mut source = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    source.write_all(bytes).unwrap();
    source.rewind().unwrap();
    source
}

#[test]
fn a_checkpoint_copy_keeps_sparse_bytes_independent_and_rejects_a_bad_digest() {
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = vec![0; 3 * (1 << 20)];
    bytes[17..22].copy_from_slice(b"saved");
    let mut source = write_private_source(&directory.path().join("source"), &bytes);
    let digest = Sha256::digest(&bytes).into();
    let stage = Staging::new(directory.path()).unwrap();
    let target = stage.path.join(VOLUME_FILE);
    clone_sparse(
        source.try_clone().unwrap(),
        &target,
        bytes.len() as u64,
        &digest,
    )
    .unwrap();
    assert_eq!(fs::read(&target).unwrap(), bytes);
    // Linux filesystems (ext4/XFS/tmpfs) keep sought zero holes unallocated; APFS reports full
    // block counts for small files extended via ftruncate after a write.
    #[cfg(target_os = "linux")]
    assert!(fs::metadata(&target).unwrap().blocks() * 512 < bytes.len() as u64);
    fs::write(&target, b"changed").unwrap();
    source.rewind().unwrap();
    let mut actual = Vec::new();
    source.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
    source.rewind().unwrap();
    let bad = stage.path.join("bad");
    assert_eq!(
        clone_sparse(source, &bad, bytes.len() as u64, &[0; 32]),
        Err(BAD_SNAPSHOT)
    );
    assert!(!bad.exists());
    drop(stage);
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn a_checkpoint_copy_accepts_somackp_v2_sparse_block_digest_on_sparse_files() {
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = vec![0_u8; 3 * (1 << 20)];
    // Leading 64 KiB block is all zero; non-zero blocks sit across multiple 1 MiB buffers.
    bytes[TEST_SPARSE_BLOCK_BYTES + 17..TEST_SPARSE_BLOCK_BYTES + 22].copy_from_slice(b"saved");
    bytes[18 * TEST_SPARSE_BLOCK_BYTES + 4096] = 0xAB;
    bytes[18 * TEST_SPARSE_BLOCK_BYTES + 4097] = 0xCD;
    bytes[19 * TEST_SPARSE_BLOCK_BYTES + 7] = 0x42;

    let mut source = write_private_source(&directory.path().join("sparse"), &bytes);
    let v2_digest = sparse_block_digest_v2(&bytes);
    let v1_digest: [u8; 32] = Sha256::digest(&bytes).into();
    assert_ne!(v2_digest, v1_digest);

    let stage = Staging::new(directory.path()).unwrap();
    let target = stage.path.join(VOLUME_FILE);
    clone_sparse(
        source.try_clone().unwrap(),
        &target,
        bytes.len() as u64,
        &v2_digest,
    )
    .unwrap();
    assert_eq!(fs::read(&target).unwrap(), bytes);
    #[cfg(target_os = "linux")]
    assert!(fs::metadata(&target).unwrap().blocks() * 512 < bytes.len() as u64);

    // An all-zero sparse file also succeeds with its SOMACKP v2 digest (matches soma-kvm).
    let zero_len = 2 * (1 << 20);
    let zero_bytes = vec![0_u8; zero_len];
    let zero_v2 = sparse_block_digest_v2(&zero_bytes);
    let expected_zero_2m: [u8; 32] = [
        0x80, 0xf2, 0xe5, 0x92, 0x67, 0xc4, 0x76, 0x28, 0x7e, 0xf2, 0xef, 0xdf, 0xae, 0xd6, 0x4a,
        0x05, 0x70, 0xc1, 0x27, 0x95, 0xaf, 0x77, 0xa6, 0xde, 0x03, 0xb1, 0xde, 0x4c, 0x00, 0xd8,
        0xee, 0x09,
    ];
    assert_eq!(zero_v2, expected_zero_2m);

    let zero_source = write_private_source(&directory.path().join("zeros"), &zero_bytes);
    let zero_target = stage.path.join("zeros.img");
    clone_sparse(zero_source, &zero_target, zero_len as u64, &zero_v2).unwrap();
    assert_eq!(fs::metadata(&zero_target).unwrap().len(), zero_len as u64);
    assert!(fs::metadata(&zero_target).unwrap().blocks() * 512 < zero_len as u64);
    assert_eq!(fs::read(&zero_target).unwrap(), zero_bytes);

    // Empty files succeed under both v2 sparse-block and legacy v1 linear digests.
    let expected_empty_v2: [u8; 32] = [
        0x8d, 0x11, 0x45, 0x38, 0xb4, 0x4f, 0x32, 0xb3, 0xcb, 0x7d, 0x04, 0x7b, 0xc5, 0x98, 0xcd,
        0x30, 0xad, 0x4d, 0x79, 0xda, 0xdd, 0xdd, 0x0f, 0xe9, 0x07, 0x5c, 0xdb, 0x9c, 0x33, 0xb8,
        0xe6, 0xa7,
    ];
    assert_eq!(sparse_block_digest_v2(&[]), expected_empty_v2);
    let empty_v1: [u8; 32] = Sha256::digest([]).into();
    let empty_source = write_private_source(&directory.path().join("empty"), &[]);
    clone_sparse(
        empty_source.try_clone().unwrap(),
        &stage.path.join("empty-v2.img"),
        0,
        &expected_empty_v2,
    )
    .unwrap();
    clone_sparse(empty_source, &stage.path.join("empty-v1.img"), 0, &empty_v1).unwrap();

    // Flipping a single bit invalidates the v2 digest and leaves no target behind.
    source.seek(SeekFrom::Start(0)).unwrap();
    let mut tampered = v2_digest;
    tampered[0] ^= 0x01;
    let bad = stage.path.join("bad-v2");
    assert_eq!(
        clone_sparse(source, &bad, bytes.len() as u64, &tampered),
        Err(BAD_SNAPSHOT)
    );
    assert!(!bad.exists());
}

#[test]
fn a_checkpoint_copy_accepts_somackp_v2_digest_for_nonzero_multiblock_and_unaligned_tail() {
    let directory = tempfile::tempdir().unwrap();
    let stage = Staging::new(directory.path()).unwrap();

    // Fixture matching soma-kvm's `SparseBlockHasher` cross-boundary unit test verbatim.
    let kvm_len = TEST_SPARSE_BLOCK_BYTES * 3 + 1234;
    let mut kvm_bytes = vec![0_u8; kvm_len];
    kvm_bytes[4096] = 0xAB;
    kvm_bytes[12288] = 0xCD;
    kvm_bytes[TEST_SPARSE_BLOCK_BYTES * 2 + 7] = 0x42;
    kvm_bytes[kvm_len - 1] = 0xFF;
    let kvm_expected: [u8; 32] = [
        0x13, 0xef, 0x23, 0x74, 0x64, 0xea, 0xde, 0x88, 0x59, 0x11, 0x58, 0x21, 0xe3, 0xae, 0xda,
        0x81, 0xf8, 0xca, 0xff, 0x79, 0x4d, 0x45, 0xf3, 0x10, 0x07, 0x1e, 0x38, 0x68, 0x18, 0x6b,
        0x0d, 0xeb,
    ];
    assert_eq!(sparse_block_digest_v2(&kvm_bytes), kvm_expected);

    let kvm_source = write_private_source(&directory.path().join("kvm-vector"), &kvm_bytes);
    let kvm_target = stage.path.join("kvm-vector.img");
    clone_sparse(kvm_source, &kvm_target, kvm_len as u64, &kvm_expected).unwrap();
    assert_eq!(fs::read(&kvm_target).unwrap(), kvm_bytes);

    // Dense multi-block file spanning > 1 MiB with a non-64 KiB-multiple trailing chunk.
    let dense_len = (1 << 20) + TEST_SPARSE_BLOCK_BYTES * 2 + 1234;
    let mut dense_bytes = vec![0_u8; dense_len];
    for (idx, byte) in dense_bytes.iter_mut().enumerate() {
        *byte = u8::try_from((idx % 251) + 1).unwrap();
    }
    let dense_v2 = sparse_block_digest_v2(&dense_bytes);
    let dense_source = write_private_source(&directory.path().join("dense"), &dense_bytes);
    let dense_target = stage.path.join("dense.img");
    clone_sparse(dense_source, &dense_target, dense_len as u64, &dense_v2).unwrap();
    assert_eq!(fs::read(&dense_target).unwrap(), dense_bytes);

    // Non-zero first block followed by an all-zero unaligned trailing chunk.
    let zero_tail_len = TEST_SPARSE_BLOCK_BYTES + 777;
    let mut zero_tail_bytes = vec![0_u8; zero_tail_len];
    zero_tail_bytes[0] = 0x5A;
    let zero_tail_v2 = sparse_block_digest_v2(&zero_tail_bytes);
    let zero_tail_source =
        write_private_source(&directory.path().join("zero-tail"), &zero_tail_bytes);
    let zero_tail_target = stage.path.join("zero-tail.img");
    clone_sparse(
        zero_tail_source,
        &zero_tail_target,
        zero_tail_len as u64,
        &zero_tail_v2,
    )
    .unwrap();
    assert_eq!(fs::read(&zero_tail_target).unwrap(), zero_tail_bytes);

    // Mutating the final byte of the unaligned trailing chunk must fail with BAD_SNAPSHOT.
    dense_bytes[dense_len - 1] ^= 0x80;
    let mutated_source = write_private_source(&directory.path().join("mutated"), &dense_bytes);
    let mutated_target = stage.path.join("mutated.img");
    assert_eq!(
        clone_sparse(mutated_source, &mutated_target, dense_len as u64, &dense_v2),
        Err(BAD_SNAPSHOT)
    );
    assert!(!mutated_target.exists());
}

#[test]
fn a_checkpoint_copy_rejects_mismatched_length_and_permissive_mode() {
    let directory = tempfile::tempdir().unwrap();
    let stage = Staging::new(directory.path()).unwrap();
    let bytes = vec![0x33_u8; TEST_SPARSE_BLOCK_BYTES + 19];
    let v2_digest = sparse_block_digest_v2(&bytes);
    let source_path = directory.path().join("strict");
    let mut source = write_private_source(&source_path, &bytes);

    let wrong_len_target = stage.path.join("wrong-len.img");
    assert_eq!(
        clone_sparse(
            source.try_clone().unwrap(),
            &wrong_len_target,
            bytes.len() as u64 + 1,
            &v2_digest
        ),
        Err(BAD_SNAPSHOT)
    );
    assert!(!wrong_len_target.exists());

    fs::set_permissions(&source_path, fs::Permissions::from_mode(0o640)).unwrap();
    source.rewind().unwrap();
    let bad_mode_target = stage.path.join("bad-mode.img");
    assert_eq!(
        clone_sparse(source, &bad_mode_target, bytes.len() as u64, &v2_digest),
        Err(BAD_SNAPSHOT)
    );
    assert!(!bad_mode_target.exists());
}

#[test]
fn a_large_sparse_checkpoint_skips_holes_via_seek_data_and_verifies_v2_digest() {
    use std::os::unix::fs::FileExt as _;

    let directory = tempfile::tempdir().unwrap();
    let stage = Staging::new(directory.path()).unwrap();
    let (length, first_off, second_base) = (512 * 1024 * 1024_u64, 4096_u64, 400 * 1024 * 1024_u64);
    let second_off = second_base + 12_288;
    let source = fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(directory.path().join("huge-sparse.raw"))
        .unwrap();
    source.set_len(length).unwrap();
    source.write_all_at(b"first-extent", first_off).unwrap();
    source.write_all_at(b"second-extent", second_off).unwrap();

    let mut hasher = Sha256::new();
    hasher.update(b"soma.sparse.sha256.v1\0");
    hasher.update(length.to_le_bytes());
    let span = u32::try_from(TEST_SPARSE_BLOCK_BYTES)
        .unwrap()
        .to_le_bytes();
    for (base, rel, data) in [
        (0_u64, 4096_usize, b"first-extent".as_slice()),
        (second_base, 12_288, b"second-extent".as_slice()),
    ] {
        let mut block = vec![0_u8; TEST_SPARSE_BLOCK_BYTES];
        block[rel..rel + data.len()].copy_from_slice(data);
        hasher.update(base.to_le_bytes());
        hasher.update(span);
        hasher.update(&block);
    }
    #[cfg(target_os = "linux")]
    assert_eq!(super::copied_bytes(&source, length), Ok(128 * 1024));
    let target_path = stage.path.join("huge-sparse.img");
    clone_sparse(source, &target_path, length, &hasher.finalize().into()).unwrap();
    let target = fs::File::open(&target_path).unwrap();
    assert_eq!(target.metadata().unwrap().len(), length);
    let mut probe = [0_u8; 13];
    target.read_exact_at(&mut probe[..12], first_off).unwrap();
    assert_eq!(&probe[..12], b"first-extent");
    target.read_exact_at(&mut probe, second_off).unwrap();
    assert_eq!(&probe, b"second-extent");
}
