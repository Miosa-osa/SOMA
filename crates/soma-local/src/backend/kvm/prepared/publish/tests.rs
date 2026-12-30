//! Linux KVM prepared-store publish tests: cache invalidation, catalog visibility, and refusals.

mod fixture;
mod held;
mod repeat;

use std::fs;

use super::*;
use crate::backend::kvm::prepared::{INCOMING, catalog_in};
use fixture::BundleFixture;

#[test]
fn publish_makes_generation_immediately_visible_in_catalog_and_is_idempotent_and_conflict_safe() {
    let root = tempfile::tempdir().expect("store root");
    let first = BundleFixture::build(b"local-publish-v1", Some("custom/live-tpl:v1"));
    let second = BundleFixture::build(b"local-publish-v2", Some("custom/live-tpl:v1"));

    let req = PublishPreparedRequest {
        reference: first.reference.clone(),
        generation_id: Some(first.generation_id.as_str().to_owned()),
        bundle_path: Some(first.bundle_dir.display().to_string()),
        ..PublishPreparedRequest::default()
    };
    let created = publish_in(root.path(), &req).expect("first publish succeeds");
    assert!(created.created);
    assert_eq!(created.summary.reference, first.reference);
    assert_eq!(
        created.summary.generation_id.as_deref(),
        Some(first.generation_id.as_str())
    );
    assert_eq!(created.summary.vcpus, Some(1));
    assert_eq!(created.summary.memory_mib, Some(128));
    assert_eq!(created.summary.disk_mib, Some(256));
    assert_eq!(created.summary.compiler_policy, Some(1));
    assert_eq!(created.summary.refusal, None);

    // Immediately visible in prepared_catalog and launch lookup cache.
    let catalog = catalog_in(root.path()).expect("catalog readable");
    assert_eq!(catalog, vec![created.summary.clone()]);
    let admitted = find(Some(root.path()), &first.reference).expect("launch lookup resolves");
    assert_eq!(admitted.id, first.generation_id);

    // Repeat publish is idempotent.
    let repeat = publish_in(root.path(), &req).expect("repeat publish is idempotent");
    assert!(!repeat.created);
    assert_eq!(repeat.summary, created.summary);

    // Conflicting generation for the same reference fails closed.
    let conflict_req = PublishPreparedRequest {
        reference: second.reference.clone(),
        generation_id: Some(second.generation_id.as_str().to_owned()),
        bundle_path: Some(second.bundle_dir.display().to_string()),
        ..PublishPreparedRequest::default()
    };
    let conflict = publish_in(root.path(), &conflict_req).expect_err("conflict must fail");
    assert!(matches!(
        conflict,
        PublishPreparedError::ReferenceConflict { .. }
    ));
    assert_eq!(
        catalog_in(root.path()).expect("catalog intact"),
        vec![created.summary]
    );
}

#[test]
fn publish_refuses_symlink_or_corrupt_archive_and_leaves_incoming_clean() {
    let root = tempfile::tempdir().expect("store root");
    let bad_dir = tempfile::tempdir().expect("bad bundle");
    std::os::unix::fs::symlink("/etc/passwd", bad_dir.path().join("generation.id"))
        .expect("create symlink");

    let req = PublishPreparedRequest {
        reference: "custom/symlink-test:v1".to_owned(),
        bundle_path: Some(bad_dir.path().display().to_string()),
        ..PublishPreparedRequest::default()
    };
    let err = publish_in(root.path(), &req).expect_err("symlinked bundle must refuse");
    assert!(matches!(err, PublishPreparedError::VerificationFailed(_)));
    assert!(
        fs::read_dir(root.path().join(INCOMING))
            .expect("incoming exists")
            .next()
            .is_none(),
        "failed publish must clean up .incoming"
    );
    assert!(
        catalog_in(root.path())
            .expect("catalog readable")
            .is_empty()
    );
}

#[test]
fn publish_refuses_corrupt_inline_base64_archive_and_leaves_store_clean() {
    let root = tempfile::tempdir().expect("store root");
    let req = PublishPreparedRequest {
        reference: "custom/corrupt-b64:v1".to_owned(),
        bundle_archive_base64: Some("bm90LWEtdGFy".to_owned()),
        ..PublishPreparedRequest::default()
    };
    let err = publish_in(root.path(), &req).expect_err("corrupt tar must refuse");
    assert!(matches!(err, PublishPreparedError::VerificationFailed(_)));
    assert!(
        fs::read_dir(root.path().join(INCOMING))
            .expect("incoming exists")
            .next()
            .is_none()
    );
    assert!(
        catalog_in(root.path())
            .expect("catalog readable")
            .is_empty()
    );
}

#[test]
fn local_compile_fails_closed_when_host_compiler_env_is_unconfigured() {
    let root = tempfile::tempdir().expect("store root");
    let req = PublishPreparedRequest {
        reference: "custom/unconfigured:v1".to_owned(),
        rootfs_tar_path: Some("/nonexistent/rootfs.tar".to_owned()),
        ..PublishPreparedRequest::default()
    };
    let err = publish_in(root.path(), &req).expect_err("unconfigured compiler must fail closed");
    assert!(matches!(err, PublishPreparedError::CompilerUnavailable(_)));
    assert!(
        catalog_in(root.path())
            .expect("catalog readable")
            .is_empty()
    );
}

/// An operator, or a second installer, replaces an entry in place. The lookup must answer with
/// what the root holds, not with the Generation this process admitted before the replacement.
#[test]
fn an_entry_replaced_on_disk_is_read_again_instead_of_served_from_the_admitted_copy() {
    let root = tempfile::tempdir().expect("store root");
    let elsewhere = tempfile::tempdir().expect("second store root");
    let first = BundleFixture::build(b"replaced-on-disk-v1", Some("custom/replaced:v1"));
    let second = BundleFixture::build(b"replaced-on-disk-v2", Some("custom/replaced:v1"));
    let request = |bundle: &BundleFixture| PublishPreparedRequest {
        reference: bundle.reference.clone(),
        generation_id: Some(bundle.generation_id.as_str().to_owned()),
        bundle_path: Some(bundle.bundle_dir.display().to_string()),
        ..PublishPreparedRequest::default()
    };
    publish_in(root.path(), &request(&first)).expect("first publish");
    publish_in(elsewhere.path(), &request(&second)).expect("second publish, in another root");
    let held = find(Some(root.path()), &first.reference).expect("admitted");
    assert_eq!(held.id, first.generation_id);

    let entry_name = |store: &std::path::Path| {
        fs::read_dir(store)
            .expect("store")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .find(|name| name.to_string_lossy().starts_with("ref-"))
            .expect("one published entry")
    };
    let name = entry_name(root.path());
    assert_eq!(
        name,
        entry_name(elsewhere.path()),
        "one reference, one name"
    );
    fs::remove_dir_all(root.path().join(&name)).expect("remove the admitted entry");
    fs::rename(elsewhere.path().join(&name), root.path().join(&name)).expect("replace the entry");

    let found = find(Some(root.path()), &first.reference).expect("the replacement resolves");
    assert_eq!(found.id, second.generation_id);
    let catalog = catalog_in(root.path()).expect("catalog readable");
    assert_eq!(
        catalog[0].generation_id.as_deref(),
        Some(second.generation_id.as_str())
    );
    // A launch that took the old Generation before the replacement still holds what it took.
    assert_eq!(held.id, first.generation_id);

    // An entry removed from the root is no longer prepared, whatever this process admitted.
    fs::remove_dir_all(root.path().join(&name)).expect("remove the entry");
    assert_eq!(
        find(Some(root.path()), &first.reference).err(),
        Some(PreparedError::NotPrepared)
    );
}

/// The whole compile ran, for minutes, before the capture that cannot work refused it.
#[test]
fn a_compile_without_a_writable_disk_is_refused_before_it_begins() {
    let root = tempfile::tempdir().expect("store root");
    let request = PublishPreparedRequest {
        reference: "custom/diskless:v1".to_owned(),
        rootfs_tar_path: Some("/nonexistent/rootfs.tar".to_owned()),
        disk_mib: Some(0),
        ..PublishPreparedRequest::default()
    };
    let refused = publish_in(root.path(), &request).expect_err("no disk to capture");
    assert!(
        matches!(&refused, PublishPreparedError::InvalidSource(reason) if reason.contains("disk_mib")),
        "{refused:?}"
    );
    assert!(!root.path().join(INCOMING).exists(), "nothing was staged");
}

/// The tool runs a guest, and the service holds its API keys in its environment.
#[test]
fn the_capture_tool_is_given_only_the_settings_of_its_jail() {
    let directory = tempfile::tempdir().expect("directory");
    let entry = directory.path().join("entry");
    // Stands in for the tool: the shell runs its first argument, which is the entry.
    fs::write(&entry, "env > \"$0.environment\"\ntest \"$1\" = 512").expect("script");
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());

    let settings = vec![("SOMA_JAIL_CGROUP_ROOT", "/sys/fs/cgroup/soma".into())];
    compile_local::certify("/bin/sh".as_ref(), &entry, 512, settings).expect("captured");

    let seen = fs::read_to_string(directory.path().join("entry.environment")).expect("listed");
    assert!(!seen.contains("CARGO_MANIFEST_DIR"));
    assert!(seen.contains("SOMA_JAIL_CGROUP_ROOT=/sys/fs/cgroup/soma\n"));

    fs::write(&entry, "echo first >&2; echo no KVM here >&2; exit 1").expect("script");
    let refused =
        compile_local::certify("/bin/sh".as_ref(), &entry, 512, Vec::new()).expect_err("failed");
    assert!(
        matches!(&refused, PublishPreparedError::CompileFailed(why) if why.ends_with("no KVM here"))
    );
}
