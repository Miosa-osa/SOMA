//! A repeated compile request: when the installed entry answers it, and when it does not.
//!
//! No test here compiles. The entry is installed from a certified bundle whose manifest records
//! the OCI manifest SOMA generates around the test's rootfs archive, which is what a compile of
//! that archive records. The one test that compiles needs a KVM host and is ignored without one.

use std::{
    fs,
    path::{Path, PathBuf},
};

use soma_generation::{Sha256Digest, prepared::rootfs_tar_digests};

use super::{super::*, fixture::BundleFixture};

/// A rootfs archive on disk and a certified bundle compiled, as far as its manifest says, from it.
struct Compiled {
    dir: tempfile::TempDir,
    archive: PathBuf,
    archive_sha256: String,
    bundle: BundleFixture,
}

impl Compiled {
    /// `reference` may hold `{manifest}`, which becomes the generated manifest digest.
    fn new(tag: &[u8], reference: &str) -> Self {
        let dir = tempfile::tempdir().expect("archive dir");
        let archive = dir.path().join("rootfs.tar");
        fs::write(&archive, tag).expect("write the archive");
        let digests = rootfs_tar_digests(&archive).expect("hash the archive");
        let reference = reference.replace("{manifest}", digests.manifest.as_str());
        let bundle = BundleFixture::certified_from(
            tag,
            Some(&reference),
            Sha256Digest::from_oci(&digests.manifest),
        );
        Self {
            dir,
            archive,
            archive_sha256: digests.archive.as_str().to_owned(),
            bundle,
        }
    }

    /// Another archive than the one the entry was compiled from.
    fn other_archive(&self) -> String {
        let other = self.dir.path().join("rebuilt.tar");
        fs::write(&other, b"a rebuilt root filesystem").expect("write the other archive");
        other.display().to_string()
    }

    fn install(&self, root: &Path) {
        publish_in(
            root,
            &PublishPreparedRequest {
                reference: self.bundle.reference.clone(),
                bundle_path: Some(self.bundle.bundle_dir.display().to_string()),
                ..PublishPreparedRequest::default()
            },
        )
        .expect("the bundle installs");
    }

    /// The compile request for this archive with the shape the bundle has.
    fn request(&self) -> PublishPreparedRequest {
        PublishPreparedRequest {
            reference: self.bundle.reference.clone(),
            rootfs_tar_path: Some(self.archive.display().to_string()),
            rootfs_tar_sha256: Some(self.archive_sha256.clone()),
            vcpus: Some(1),
            memory_mib: Some(256),
            disk_mib: Some(256),
            ..PublishPreparedRequest::default()
        }
    }
}

/// This host has no compiler configured, so anything that reaches the compiler is refused, and
/// an answer of `200` can only have come from the installed entry.
#[test]
fn a_repeated_compile_is_answered_from_the_installed_entry_only_when_it_matches() {
    let root = tempfile::tempdir().expect("store root");
    let compiled = Compiled::new(b"local-compile-repeat", "custom/repeat:v1");
    compiled.install(root.path());
    let id = Some(compiled.bundle.generation_id.as_str().to_owned());

    let repeat = PublishPreparedRequest {
        reuse_existing: true,
        ..compiled.request()
    };
    let answered = publish_in(root.path(), &repeat).expect("the installed entry answers");
    assert!(!answered.created);
    assert_eq!(answered.summary.generation_id, id);
    let named = PublishPreparedRequest {
        generation_id: id,
        ..compiled.request()
    };
    assert!(!publish_in(root.path(), &named).expect("named").created);

    // The tag was reused for a rebuilt root filesystem. The entry was compiled from another
    // archive, so it must not be reported as the result of this request.
    let rebuilt = PublishPreparedRequest {
        rootfs_tar_path: Some(compiled.other_archive()),
        rootfs_tar_sha256: None,
        ..repeat.clone()
    };
    // An archive that is not the one the caller hashed is refused, entry or no entry.
    let replaced = PublishPreparedRequest {
        rootfs_tar_path: rebuilt.rootfs_tar_path.clone(),
        ..repeat.clone()
    };
    assert!(matches!(
        publish_in(root.path(), &replaced),
        Err(PublishPreparedError::VerificationFailed(_))
    ));

    // A tag the caller does not ask to reuse, another shape, and another identity go on to the
    // compiler too, which is where a different Generation would be refused as a conflict.
    for compiles in [
        rebuilt,
        compiled.request(),
        PublishPreparedRequest {
            memory_mib: Some(512),
            ..repeat.clone()
        },
        PublishPreparedRequest {
            generation_id: Some(format!("sha256:{}", "c".repeat(64))),
            ..repeat
        },
    ] {
        assert!(matches!(
            publish_in(root.path(), &compiles),
            Err(PublishPreparedError::CompilerUnavailable(_))
        ));
    }
}

/// A repeat that arrives while the first compile is still running finds no entry, compiles, and
/// loses the commit. The compile step here is that loser: it installs the winner's entry and
/// reports the conflict a real compile reports.
#[test]
fn a_compile_that_loses_the_commit_is_answered_by_the_winner_only_when_it_matches() {
    let lost = |compiled: &Compiled, request: &PublishPreparedRequest| {
        let root = tempfile::tempdir().expect("store root");
        let outcome = publish_with(root.path(), request, |root, request, _| {
            compiled.install(root);
            Err(PublishPreparedError::ReferenceConflict {
                reference: request.reference.clone(),
                existing_generation_id: compiled.bundle.generation_id.as_str().to_owned(),
                requested_generation_id: format!("sha256:{}", "d".repeat(64)),
            })
        });
        outcome.map(|answered| (answered.created, answered.summary.generation_id))
    };
    let tagged = Compiled::new(b"local-compile-race", "custom/race:v1");
    let pinned = Compiled::new(b"local-compile-race-pinned", "custom/race@{manifest}");
    let winner = |compiled: &Compiled| {
        Ok((
            false,
            Some(compiled.bundle.generation_id.as_str().to_owned()),
        ))
    };

    let reuse = PublishPreparedRequest {
        reuse_existing: true,
        ..tagged.request()
    };
    assert_eq!(lost(&tagged, &reuse), winner(&tagged));
    let named = PublishPreparedRequest {
        generation_id: Some(tagged.bundle.generation_id.as_str().to_owned()),
        ..tagged.request()
    };
    assert_eq!(lost(&tagged, &named), winner(&tagged));
    assert_eq!(lost(&pinned, &pinned.request()), winner(&pinned));

    // The conflict stands for a caller that asked for none of the three, for another shape, and
    // for a winner compiled from another archive.
    for conflicts in [
        tagged.request(),
        PublishPreparedRequest {
            memory_mib: Some(512),
            ..reuse.clone()
        },
        PublishPreparedRequest {
            rootfs_tar_path: Some(tagged.other_archive()),
            rootfs_tar_sha256: None,
            ..reuse
        },
    ] {
        assert!(matches!(
            lost(&tagged, &conflicts),
            Err(PublishPreparedError::ReferenceConflict { .. })
        ));
    }
}

/// The shape and source comparison is only as good as its agreement with what a compile writes
/// into a manifest, and only a compile can show that.
///
/// `SOMA_TEST_ROOTFS_TAR` names a rootfs archive that boots to readiness on this host, and the
/// `SOMA_PREPARE_*`, `SOMA_EROFS_TOOLS`, `SOMA_E2FSPROGS` and `SOMA_CAPTURE_SNAPSHOT_BIN`
/// variables configure the host compiler as they do for the service.
#[test]
#[ignore = "requires /dev/kvm, a configured host compiler, and SOMA_TEST_ROOTFS_TAR"]
fn a_compiled_entry_answers_the_repeat_of_its_own_request() {
    let archive = std::env::var("SOMA_TEST_ROOTFS_TAR").expect("SOMA_TEST_ROOTFS_TAR is set");
    let root = tempfile::tempdir().expect("store root");
    fs::set_permissions(
        root.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .expect("private store root");
    let digests = rootfs_tar_digests(Path::new(&archive)).expect("hash the archive");
    for (reference, shape) in [
        ("custom/compiled-repeat:fixed", (None, None)),
        ("custom/compiled-repeat:resize", (Some(512), Some(1024))),
    ] {
        let request = PublishPreparedRequest {
            reference: reference.to_owned(),
            rootfs_tar_path: Some(archive.clone()),
            rootfs_tar_sha256: Some(digests.archive.as_str().to_owned()),
            reuse_existing: true,
            memory_mib: shape.0,
            ceiling_mib: shape.1,
            ..PublishPreparedRequest::default()
        };
        let first = publish_in(root.path(), &request).expect("the compile installs an entry");
        assert!(first.created);
        assert_eq!(
            first.summary.oci_manifest_digest.as_deref(),
            Some(digests.manifest.as_str())
        );
        // No compiler from here on: only the installed entry can answer.
        let repeat = publish_with(root.path(), &request, |_, _, _| {
            Err(PublishPreparedError::CompilerUnavailable(
                "a repeat must not compile".to_owned(),
            ))
        })
        .expect("the compiled entry answers the repeat");
        assert!(!repeat.created);
        assert_eq!(repeat.summary, first.summary);
    }
}
