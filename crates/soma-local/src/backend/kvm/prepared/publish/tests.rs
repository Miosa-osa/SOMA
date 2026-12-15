//! Linux KVM prepared-store publish tests: cache invalidation, catalog visibility, and refusals.

mod fixture;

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
    assert_eq!(created.summary.memory_mib, Some(256));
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
