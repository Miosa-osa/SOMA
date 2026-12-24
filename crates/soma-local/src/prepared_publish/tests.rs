use super::*;

fn bundle_req(reference: &str) -> PublishPreparedRequest {
    PublishPreparedRequest {
        reference: reference.to_owned(),
        bundle_path: Some("/var/lib/soma/incoming/bundle".to_owned()),
        ..PublishPreparedRequest::default()
    }
}

#[test]
fn valid_bundle_and_compile_requests_pass_validation() {
    let digest = format!("sha256:{}", "a".repeat(64));
    assert!(
        bundle_req(&format!("custom/template@{digest}"))
            .validate()
            .is_ok()
    );
    assert!(bundle_req("custom/template:v1").validate().is_ok());
    assert!(
        PublishPreparedRequest {
            reference: "custom/template:v2".to_owned(),
            rootfs_tar_path: Some("/var/tmp/rootfs.tar.gz".to_owned()),
            vcpus: Some(2),
            memory_mib: Some(1024),
            ceiling_mib: Some(4096),
            disk_mib: Some(10240),
            ttl_seconds: Some(3600),
            ..PublishPreparedRequest::default()
        }
        .validate()
        .is_ok()
    );
    assert!(
        PublishPreparedRequest {
            reference: "custom/inline:v1".to_owned(),
            bundle_archive_base64: Some("aGVsbG8=".to_owned()),
            ..PublishPreparedRequest::default()
        }
        .validate()
        .is_ok()
    );
}

#[test]
fn invalid_references_and_sources_are_refused() {
    for bad in [
        "",
        "../escape:1",
        "foo/../bar:1",
        "/abs/path:1",
        "has space:1",
        "bad\nref:1",
        "bad\0ref:1",
        "img@sha256:nothex",
    ] {
        assert!(matches!(
            bundle_req(bad).validate(),
            Err(PublishPreparedError::InvalidReference(_))
        ));
    }

    // Missing source
    assert!(matches!(
        PublishPreparedRequest {
            reference: "custom/template:v1".to_owned(),
            ..PublishPreparedRequest::default()
        }
        .validate(),
        Err(PublishPreparedError::InvalidSource(_))
    ));

    // Multiple sources
    assert!(matches!(
        PublishPreparedRequest {
            reference: "custom/template:v1".to_owned(),
            bundle_path: Some("/a".to_owned()),
            rootfs_tar_path: Some("/b.tar".to_owned()),
            ..PublishPreparedRequest::default()
        }
        .validate(),
        Err(PublishPreparedError::InvalidSource(_))
    ));

    // Shape fields rejected on prebuilt bundle
    assert!(matches!(
        PublishPreparedRequest {
            reference: "custom/template:v1".to_owned(),
            bundle_path: Some("/a".to_owned()),
            memory_mib: Some(1024),
            ..PublishPreparedRequest::default()
        }
        .validate(),
        Err(PublishPreparedError::InvalidSource(_))
    ));

    // Invalid base64
    assert!(matches!(
        PublishPreparedRequest {
            reference: "custom/template:v1".to_owned(),
            bundle_archive_base64: Some("not-valid-b64!".to_owned()),
            ..PublishPreparedRequest::default()
        }
        .validate(),
        Err(PublishPreparedError::InvalidSource(_))
    ));
}

#[test]
fn the_compile_only_options_are_refused_where_they_mean_nothing() {
    let digest = format!("sha256:{}", "a".repeat(64));
    let compile = |sha: Option<&str>| PublishPreparedRequest {
        reference: "custom/template:v1".to_owned(),
        rootfs_tar_path: Some("/var/tmp/rootfs.tar".to_owned()),
        rootfs_tar_sha256: sha.map(str::to_owned),
        reuse_existing: true,
        ..PublishPreparedRequest::default()
    };
    assert!(compile(Some(&digest)).validate().is_ok());
    for refused in [
        compile(Some("sha256:nothex")),
        PublishPreparedRequest {
            rootfs_tar_path: None,
            oci_layout_path: Some("/var/tmp/layout".to_owned()),
            ..compile(Some(&digest))
        },
        PublishPreparedRequest {
            reuse_existing: true,
            ..bundle_req("custom/template:v1")
        },
    ] {
        assert!(matches!(
            refused.validate(),
            Err(PublishPreparedError::InvalidSource(_))
        ));
    }
}
