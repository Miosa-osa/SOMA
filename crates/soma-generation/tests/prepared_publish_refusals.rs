//! Hostile and corrupted bundle refusal tests for prepared Generation ingest.

mod support;

use std::{fs, path::Path};

use soma_generation::{PreparedBundleSource, PreparedPublishErrorKind, publish_prepared_bundle};
use support::prepared_fixture::CertifiedBundleFixture;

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
