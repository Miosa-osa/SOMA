//! What a prepared store that already holds entries, or was left by a crash, does to a publish.

mod support;

use std::{
    fs::{self, File},
    io::Write as _,
    path::Path,
    sync::OnceLock,
};

use soma_generation::{
    PreparedBundleSource, PreparedPublishErrorKind, PreparedPublishOutcome,
    entry_name_for_reference, publish_prepared_bundle, validate_prepared_reference,
};
use support::prepared_fixture::CertifiedBundleFixture;

fn shared_bundle() -> &'static CertifiedBundleFixture {
    static FIXTURE: OnceLock<CertifiedBundleFixture> = OnceLock::new();
    FIXTURE.get_or_init(|| CertifiedBundleFixture::build(b"store-state-fixture-v1"))
}

fn publish(
    root: &Path,
    source: &PreparedBundleSource<'_>,
) -> Result<PreparedPublishOutcome, soma_generation::PreparedPublishError> {
    let fixture = shared_bundle();
    publish_prepared_bundle(
        root,
        &fixture.reference,
        Some(&fixture.generation_id),
        source,
    )
}

#[test]
fn a_published_entry_is_itself_a_bundle_another_store_accepts() {
    let origin = tempfile::tempdir().expect("origin");
    let bundle = PreparedBundleSource::Directory(&shared_bundle().bundle_dir);
    let entry = publish(origin.path(), &bundle).expect("publish").entry_path;
    // A certified entry carries its sparse memory image under `snapshot/`, which no source
    // ingests: the directory walk passes it by, and the archive must step over it as well.
    fs::create_dir(entry.join("snapshot")).expect("snapshot directory");
    let mut memory = File::create(entry.join("snapshot/memory")).expect("memory image");
    memory.write_all(&[0x5a; 4096]).expect("resident page");
    memory.set_len(64 << 20).expect("a hole behind it");
    drop(memory);
    // The capture tool leaves these two beside it.
    fs::write(
        entry.join("capture-console.log"),
        b"soma-guest-agent: ready",
    )
    .expect("console");
    File::create(entry.join("capture-volume.img"))
        .and_then(|volume| volume.set_len(1 << 30))
        .expect("an empty volume");
    let archive = origin.path().join("entry.tar");
    let mut builder = tar::Builder::new(File::create(&archive).expect("create tar"));
    builder.append_dir_all(".", &entry).expect("append entry");
    builder.finish().expect("finish tar");

    for source in [
        PreparedBundleSource::Directory(&entry),
        PreparedBundleSource::ArchiveFile(&archive),
    ] {
        let second = tempfile::tempdir().expect("second store");
        let copied = publish(second.path(), &source).expect("the entry republishes");
        assert!(copied.created);
        assert!(!copied.entry_path.join("capture-console.log").exists());
        assert!(!copied.entry_path.join("capture-volume.img").exists());
    }
}

#[test]
fn a_publish_reclaims_stages_whose_owner_died_and_leaves_live_ones() {
    let root = tempfile::tempdir().expect("store root");
    let incoming = root.path().join(".incoming");
    let stage = |name: &str| {
        let path = incoming.join(name);
        fs::create_dir_all(path.join("store")).expect("create stage");
        path
    };
    let abandoned = [stage("publish-1-0"), stage("compile-1-0")];
    // A live stage of a process with this same identifier, as two containers sharing a store have.
    let live = stage(&format!("publish-{}-0", std::process::id()));
    let lease = File::open(&live).expect("open live stage");
    lease.try_lock().expect("hold live stage");
    let other_tool = stage("template.abcdefgh");

    let bundle = PreparedBundleSource::Directory(&shared_bundle().bundle_dir);
    publish(root.path(), &bundle).expect("publish beside other stages");

    assert!(abandoned.iter().all(|path| !path.exists()));
    assert!(live.is_dir());
    assert!(other_tool.is_dir());
}

#[test]
fn a_damaged_entry_blocks_only_the_reference_it_may_claim() {
    let damaged = |name: &str| {
        let root = tempfile::tempdir().expect("store root");
        let entry = root.path().join(name);
        fs::create_dir_all(&entry).expect("create entry");
        fs::write(entry.join("reference"), [0xff; 8]).expect("write damaged reference");
        root
    };
    let named = |reference: &str| {
        entry_name_for_reference(&validate_prepared_reference(reference).expect("reference"))
    };
    let bundle = PreparedBundleSource::Directory(&shared_bundle().bundle_dir);

    let unrelated = damaged(&named("custom/unrelated:v1"));
    assert!(publish(unrelated.path(), &bundle).expect("publish").created);

    // A name no publisher derives from a reference cannot rule the damaged entry out.
    let undecidable = damaged("legacy");
    let error = publish(undecidable.path(), &bundle).expect_err("the claim is undecidable");
    assert_eq!(error.kind(), PreparedPublishErrorKind::StoreUnavailable);
    assert!(error.detail().contains("legacy"), "{}", error.detail());
}
