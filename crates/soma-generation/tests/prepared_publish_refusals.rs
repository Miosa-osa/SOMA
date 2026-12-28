//! Hostile and corrupted bundle refusal tests for prepared Generation ingest.

mod support;

use std::{fs, path::Path};

use soma_generation::{
    CompileErrorKind, CompilePhase, CompilerProfile, PreparedBundleSource,
    PreparedPublishErrorKind, Sha256Digest, publish_prepared_bundle, verify_generation,
};
use support::prepared_fixture::{CertifiedBundleFixture, EXT4_LOG_BLOCK_SIZE_4K, MEMORY_BYTES};

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("mkdir");
    for entry in fs::read_dir(from).expect("readdir") {
        let entry = entry.expect("entry");
        let dst = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &dst);
        } else {
            fs::copy(entry.path(), dst).expect("copy");
        }
    }
}

fn incoming_children(root: &Path) -> Vec<String> {
    let incoming = root.join(".incoming");
    if !incoming.exists() {
        return Vec::new();
    }
    fs::read_dir(incoming)
        .expect("read .incoming")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn non_incoming_entries(root: &Path) -> Vec<String> {
    fs::read_dir(root)
        .expect("read store root")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name != ".incoming")
        .collect()
}

#[test]
fn tampered_truncated_symlinked_and_uncertified_bundles_are_refused_with_clean_staging() {
    let fixture = CertifiedBundleFixture::build(b"refusal-fixture-v1");
    let store_root = tempfile::tempdir().expect("store root");

    // 1. Tampered SHA-256 blob
    let tampered = tempfile::tempdir().expect("tampered");
    copy_dir(&fixture.bundle_dir, tampered.path());
    let blob = tampered
        .path()
        .join("store/v1/blobs/sha256")
        .join(&fixture.root_blob_hex);
    let mut bytes = fs::read(&blob).expect("read root blob");
    bytes[0] ^= 0xff;
    fs::write(&blob, bytes).expect("corrupt blob");
    let err = publish_prepared_bundle(
        store_root.path(),
        &fixture.reference,
        None,
        &PreparedBundleSource::Directory(tampered.path()),
    )
    .expect_err("tampered blob must refuse");
    assert_eq!(err.kind(), PreparedPublishErrorKind::VerificationFailed);

    // 2. Truncated artifact blob
    let truncated = tempfile::tempdir().expect("truncated");
    copy_dir(&fixture.bundle_dir, truncated.path());
    let blob = truncated
        .path()
        .join("store/v1/blobs/sha256")
        .join(&fixture.root_blob_hex);
    fs::write(&blob, b"short").expect("truncate blob");
    let err = publish_prepared_bundle(
        store_root.path(),
        &fixture.reference,
        None,
        &PreparedBundleSource::Directory(truncated.path()),
    )
    .expect_err("truncated blob must refuse");
    assert_eq!(err.kind(), PreparedPublishErrorKind::VerificationFailed);

    // 3. Uncertified Candidate (missing generation.id)
    let uncertified = tempfile::tempdir().expect("uncertified");
    copy_dir(&fixture.bundle_dir, uncertified.path());
    fs::remove_file(uncertified.path().join("generation.id")).expect("remove id");
    let err = publish_prepared_bundle(
        store_root.path(),
        &fixture.reference,
        None,
        &PreparedBundleSource::Directory(uncertified.path()),
    )
    .expect_err("uncertified candidate must refuse");
    assert_eq!(err.kind(), PreparedPublishErrorKind::VerificationFailed);

    // 4. Symlink inside bundle directory
    #[cfg(unix)]
    {
        let linked = tempfile::tempdir().expect("linked");
        copy_dir(&fixture.bundle_dir, linked.path());
        std::os::unix::fs::symlink(
            linked.path().join("reference"),
            linked.path().join("evil-link"),
        )
        .expect("create symlink");
        let err = publish_prepared_bundle(
            store_root.path(),
            &fixture.reference,
            None,
            &PreparedBundleSource::Directory(linked.path()),
        )
        .expect_err("symlinked file in bundle must refuse");
        assert_eq!(err.kind(), PreparedPublishErrorKind::VerificationFailed);
    }

    // 5. Symlink inside tar archive
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        builder
            .append_link(&mut header, "generation.id", "/etc/passwd")
            .expect("append symlink");
        builder.finish().expect("finish tar");
    }
    let err = publish_prepared_bundle(
        store_root.path(),
        &fixture.reference,
        None,
        &PreparedBundleSource::ArchiveBytes(&tar_bytes),
    )
    .expect_err("symlink entry in tar must refuse");
    assert_eq!(err.kind(), PreparedPublishErrorKind::VerificationFailed);

    // 6. Pinned OCI digest mismatch
    let wrong_pin = format!("custom/fixture@sha256:{}", "0".repeat(64));
    let err = publish_prepared_bundle(
        store_root.path(),
        &wrong_pin,
        None,
        &PreparedBundleSource::Directory(&fixture.bundle_dir),
    )
    .expect_err("mismatched OCI digest pin must refuse");
    assert_eq!(err.kind(), PreparedPublishErrorKind::VerificationFailed);

    assert!(incoming_children(store_root.path()).is_empty());
    assert!(non_incoming_entries(store_root.path()).is_empty());
}

#[test]
fn self_consistent_bundles_with_an_unusable_snapshot_or_superblock_fail_verification() {
    let foreign = CertifiedBundleFixture::build_with(
        b"foreign-snapshot",
        EXT4_LOG_BLOCK_SIZE_4K,
        Some(Sha256Digest::of(b"another candidate")),
        MEMORY_BYTES,
    );
    // 66 is 2 modulo the width of a `u64`, so a masked shift reads it as a 4 KiB block.
    let superblock =
        CertifiedBundleFixture::build_with(b"hostile-superblock", 66, None, MEMORY_BYTES);
    // Every start of it is refused, so it must not pass for a ready image before the first.
    let resized = CertifiedBundleFixture::build_with(
        b"captured-with-other-memory",
        EXT4_LOG_BLOCK_SIZE_4K,
        None,
        MEMORY_BYTES / 2,
    );

    for fixture in [foreign, superblock, resized] {
        let error = verify_generation(
            &fixture.bundle_dir.join("store"),
            &fixture.generation_id,
            &CompilerProfile::v1(),
        )
        .expect_err("the bundle must not verify");
        assert_eq!(error.phase(), CompilePhase::VerifyGeneration);
        assert_eq!(error.kind(), CompileErrorKind::Integrity);
    }
}

#[test]
fn archive_entries_and_headers_are_bounded_even_when_the_entries_are_skipped() {
    let mut many = tar::Builder::new(Vec::new());
    for index in 0..5_000 {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        many.append_data(&mut header, format!("snapshot/{index}"), std::io::empty())
            .expect("append skipped entry");
    }
    let mut long_name = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(0);
    let name = format!("snapshot/{}", "n".repeat(9 * 1024 * 1024));
    long_name
        .append_data(&mut header, name, std::io::empty())
        .expect("append long name");

    for (archive, bound) in [(many, "entry count"), (long_name, "entry metadata")] {
        let store_root = tempfile::tempdir().expect("store root");
        let bytes = archive.into_inner().expect("finish tar");
        let error = publish_prepared_bundle(
            store_root.path(),
            "custom/fixture:v1",
            None,
            &PreparedBundleSource::ArchiveBytes(&bytes),
        )
        .expect_err("an unbounded archive must refuse");
        assert_eq!(error.kind(), PreparedPublishErrorKind::VerificationFailed);
        assert!(error.detail().contains(bound), "{}", error.detail());
    }
}

#[test]
fn a_directory_bundle_is_held_to_the_hole_bound_an_archive_is() {
    let fixture = CertifiedBundleFixture::build(b"hole-bound-fixture-v1");
    let bundle = tempfile::tempdir().expect("bundle");
    copy_dir(&fixture.bundle_dir, bundle.path());
    // One blob that stores nothing and declares more zeros than any disk holds: reading it
    // back to find its name wrong would cost 161 GiB of hashing for a file that costs nothing.
    let hollow = bundle
        .path()
        .join("store/v1/blobs/sha256")
        .join("0".repeat(64));
    fs::File::create(&hollow)
        .and_then(|file| file.set_len(161 << 30))
        .expect("a sparse blob");

    let store_root = tempfile::tempdir().expect("store root");
    let error = publish_prepared_bundle(
        store_root.path(),
        &fixture.reference,
        Some(&fixture.generation_id),
        &PreparedBundleSource::Directory(bundle.path()),
    )
    .expect_err("refused");
    assert!(
        error.detail().contains("sparse holes"),
        "{}",
        error.detail()
    );
    assert!(incoming_children(store_root.path()).is_empty());
}
