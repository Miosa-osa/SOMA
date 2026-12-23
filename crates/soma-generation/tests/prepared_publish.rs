//! End-to-end verification of atomic prepared Generation ingest, idempotency, archive
//! extraction, and custom rootfs OCI layout compilation.

mod support;

use std::{
    fs::{self, File},
    io::Write as _,
    path::Path,
    sync::OnceLock,
};

use flate2::{Compression, write::GzEncoder};
use soma::OciPlatform;
use soma_generation::{
    CompilerProfile, ImportLimits, ImportOciLayout, NormalizeOciRootfs, OciSelection,
    PreparedBundleSource, PreparedCompileShape, PreparedPublishErrorKind, RootfsLimits,
    admit_installed_generation, build_oci_layout_from_rootfs_tar, import_oci_layout,
    normalize_oci_rootfs, publish_prepared_bundle, select_compiler_profile,
    validate_prepared_reference, verify_generation,
};
use support::prepared_fixture::CertifiedBundleFixture;

fn shared_bundle() -> &'static CertifiedBundleFixture {
    static FIXTURE: OnceLock<CertifiedBundleFixture> = OnceLock::new();
    FIXTURE.get_or_init(|| CertifiedBundleFixture::build(b"primary-custom-template-v1"))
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

fn tar_gz_bundle(bundle_dir: &Path, archive_path: &Path) {
    let file = File::create(archive_path).expect("create tar.gz");
    let encoder = GzEncoder::new(file, Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    builder
        .append_dir_all(".", bundle_dir)
        .expect("append bundle dir");
    let encoder = builder.into_inner().expect("finish tar");
    encoder.finish().expect("finish gzip");
}

#[test]
fn reference_validation_accepts_clean_and_pinned_and_refuses_hostile_values() {
    let valid_digest = format!("sha256:{}", "a".repeat(64));
    for ok in [
        "node:22".to_owned(),
        "custom/my-template:v1.2".to_owned(),
        format!("registry.local/ns/img@{valid_digest}"),
        format!("custom/img:v1@{valid_digest}"),
    ] {
        assert!(validate_prepared_reference(&ok).is_ok(), "{ok}");
    }
    for bad in [
        String::new(),
        " ".to_owned(),
        "has space:1".to_owned(),
        "bad\nref:1".to_owned(),
        "bad\0ref:1".to_owned(),
        "../escape:1".to_owned(),
        "foo/../bar:1".to_owned(),
        "/leading/slash:1".to_owned(),
        "trailing/slash/".to_owned(),
        "back\\slash:1".to_owned(),
        "-leading-dash:1".to_owned(),
        "img:".to_owned(),
        format!("@{valid_digest}"),
        "img@sha256:short".to_owned(),
        format!("img@sha256:{}", "A".repeat(64)),
        "a".repeat(1025),
    ] {
        let error = validate_prepared_reference(&bad).expect_err(&format!("must reject {bad:?}"));
        assert_eq!(error.kind(), PreparedPublishErrorKind::InvalidReference);
    }
}

#[test]
fn publish_verifies_installs_atomically_and_is_idempotent_on_repeat() {
    let fixture = shared_bundle();
    let store_root = tempfile::tempdir().expect("store root");

    let first = publish_prepared_bundle(
        store_root.path(),
        &fixture.reference,
        Some(&fixture.generation_id),
        &PreparedBundleSource::Directory(&fixture.bundle_dir),
    )
    .expect("first publish succeeds");
    assert!(first.created);
    assert_eq!(first.generation_id, fixture.generation_id);
    assert_eq!(first.reference, fixture.reference);
    assert!(first.entry_path.join("publication.json").is_file());
    assert!(incoming_children(store_root.path()).is_empty());

    let profile = CompilerProfile::v1();
    let verified = verify_generation(
        &first.entry_path.join("store"),
        &first.generation_id,
        &profile,
    )
    .expect("published entry passes full verify_generation");
    assert!(verified.launchable);
    let admitted = admit_installed_generation(
        &first.entry_path.join("store"),
        &first.generation_id,
        &profile,
    )
    .expect("published entry passes admit_installed_generation");
    assert_eq!(admitted.id, fixture.generation_id);

    let repeat = publish_prepared_bundle(
        store_root.path(),
        &fixture.reference,
        Some(&fixture.generation_id),
        &PreparedBundleSource::Directory(&fixture.bundle_dir),
    )
    .expect("repeat publish is idempotent");
    assert!(!repeat.created);
    assert_eq!(repeat.entry_path, first.entry_path);
    assert_eq!(repeat.generation_id, first.generation_id);
    assert!(incoming_children(store_root.path()).is_empty());
}

#[test]
fn publish_accepts_gzipped_tar_bundle_archive_and_cleans_incoming() {
    let fixture = shared_bundle();
    let work = tempfile::tempdir().expect("work dir");
    let store_root = work.path().join("store-root");
    fs::create_dir_all(&store_root).expect("store root");
    let archive = work.path().join("bundle.tar.gz");
    tar_gz_bundle(&fixture.bundle_dir, &archive);

    let published = publish_prepared_bundle(
        &store_root,
        &fixture.reference,
        Some(&fixture.generation_id),
        &PreparedBundleSource::ArchiveFile(&archive),
    )
    .expect("archive publish succeeds");
    assert!(published.created);
    assert_eq!(published.generation_id, fixture.generation_id);
    assert!(incoming_children(&store_root).is_empty());
}

#[test]
fn conflicting_generation_for_claimed_reference_fails_closed_leaving_existing_intact() {
    let first_bundle = shared_bundle();
    let second_bundle = CertifiedBundleFixture::build(b"conflicting-custom-template-v2");
    let store_root = tempfile::tempdir().expect("store root");
    let shared_ref = "custom/shared-tag:v1";

    let first_copy = tempfile::tempdir().expect("copy1");
    copy_dir(&first_bundle.bundle_dir, first_copy.path());
    fs::write(first_copy.path().join("reference"), shared_ref).expect("rewrite ref");

    let second_copy = tempfile::tempdir().expect("copy2");
    copy_dir(&second_bundle.bundle_dir, second_copy.path());
    fs::write(second_copy.path().join("reference"), shared_ref).expect("rewrite ref");

    let published = publish_prepared_bundle(
        store_root.path(),
        shared_ref,
        Some(&first_bundle.generation_id),
        &PreparedBundleSource::Directory(first_copy.path()),
    )
    .expect("first publish");
    assert!(published.created);

    let conflict = publish_prepared_bundle(
        store_root.path(),
        shared_ref,
        Some(&second_bundle.generation_id),
        &PreparedBundleSource::Directory(second_copy.path()),
    )
    .expect_err("conflicting generation_id must refuse");
    assert_eq!(conflict.kind(), PreparedPublishErrorKind::ReferenceConflict);
    assert_eq!(
        conflict.existing_generation_id(),
        Some(&first_bundle.generation_id)
    );
    assert_eq!(
        conflict.requested_generation_id(),
        Some(&second_bundle.generation_id)
    );
    assert!(incoming_children(store_root.path()).is_empty());
    assert_eq!(
        fs::read_to_string(published.entry_path.join("generation.id")).expect("id intact"),
        first_bundle.generation_id.as_str()
    );
}

#[test]
fn rootfs_tar_and_tar_gz_wrap_into_valid_oci_layouts_and_normalize() {
    let dir = tempfile::tempdir().expect("rootfs tempdir");
    let raw_tar = support::tar_layer(b"hello custom template\n");
    let tar_path = dir.path().join("rootfs.tar");
    fs::write(&tar_path, &raw_tar).expect("write tar");

    let gz_path = dir.path().join("rootfs.tar.gz");
    {
        let file = File::create(&gz_path).expect("create gz");
        let mut encoder = GzEncoder::new(file, Compression::fast());
        encoder.write_all(&raw_tar).expect("write gz");
        encoder.finish().expect("finish gz");
    }

    // Concatenated members are one valid gzip stream, and every member belongs to the layer.
    let members_path = dir.path().join("rootfs-members.tar.gz");
    let mut members = Vec::new();
    for part in raw_tar.chunks(raw_tar.len().div_ceil(2)) {
        let mut encoder = GzEncoder::new(&mut members, Compression::fast());
        encoder.write_all(part).expect("write member");
        encoder.finish().expect("finish member");
    }
    fs::write(&members_path, members).expect("write members");

    for (label, path) in [
        ("plain", &tar_path),
        ("gzip", &gz_path),
        ("gzip-members", &members_path),
    ] {
        let layout = dir.path().join(format!("layout-{label}"));
        let store = dir.path().join(format!("store-{label}"));
        fs::create_dir_all(&layout).expect("layout dir");
        fs::create_dir_all(&store).expect("store dir");
        let digest = build_oci_layout_from_rootfs_tar(path, &layout).expect("build OCI layout");
        let platform = OciPlatform::linux_amd64();
        let imported = import_oci_layout(ImportOciLayout::new(
            &layout,
            &store,
            OciSelection::Platform(&platform),
            ImportLimits::default(),
        ))
        .expect("import wrapped layout");
        assert_eq!(imported.workload().manifest_digest(), &digest);
        let normalized = normalize_oci_rootfs(NormalizeOciRootfs::new(
            &imported,
            &store,
            RootfsLimits::default(),
        ))
        .expect("normalize wrapped rootfs");
        assert!(normalized.entry_count() >= 2);
    }

    let fixed = select_compiler_profile(&PreparedCompileShape::default()).expect("default shape");
    assert_eq!(fixed.policy_version, 1);
    let live = select_compiler_profile(&PreparedCompileShape {
        vcpus: 2,
        memory_mib: 1024,
        ceiling_mib: Some(4096),
        disk_mib: 10240,
        compiler_policy: None,
        ttl_seconds: 3600,
    })
    .expect("live resize shape");
    assert_eq!(live.policy_version, 3);
}
