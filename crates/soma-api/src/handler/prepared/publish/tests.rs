use soma_local::{PreparedSummary, PublishPreparedError, PublishPreparedOutcome};

use super::publish_with;
use crate::tenant::identify;

fn summary() -> PreparedSummary {
    PreparedSummary {
        reference: "custom/my-template:v1".to_owned(),
        generation_id: Some(format!("sha256:{}", "a".repeat(64))),
        vcpus: Some(2),
        memory_mib: Some(1024),
        ceiling_mib: Some(4096),
        disk_mib: Some(10240),
        volume_class_gib: None,
        extra_volume_slots: Some(0),
        compiler_policy: Some(3),
        oci_manifest_digest: Some(format!("sha256:{}", "b".repeat(64))),
        refusal: None,
    }
}

#[test]
fn publish_returns_201_on_create_and_200_on_idempotent_match_with_prepared_summary() {
    let platform = identify(Some("soma-platform")).expect("platform tenant");
    let body = br#"{"reference":"custom/my-template:v1","bundle_path":"/tmp/bundle"}"#;

    let created = publish_with("prepared.publish", body, &platform, |_| {
        Ok(PublishPreparedOutcome {
            summary: summary(),
            created: true,
        })
    })
    .expect("created response");
    assert_eq!(created.status, 201);
    let json: serde_json::Value = serde_json::from_slice(&created.body).expect("json");
    assert_eq!(json["operation"], "prepared.publish");
    assert_eq!(json["result"]["reference"], "custom/my-template:v1");
    assert_eq!(
        json["result"]["generation_id"],
        format!("sha256:{}", "a".repeat(64))
    );
    assert_eq!(json["result"]["vcpus"], 2);
    assert_eq!(json["result"]["memory_mib"], 1024);
    assert_eq!(json["result"]["ceiling_mib"], 4096);
    assert_eq!(json["result"]["disk_mib"], 10240);
    assert!(json["result"]["volume_class_gib"].is_null());
    assert_eq!(json["result"]["compiler_policy"], 3);
    assert!(json["result"].get("refusal").is_none());

    let repeat = publish_with("prepared.publish", body, &platform, |_| {
        Ok(PublishPreparedOutcome {
            summary: summary(),
            created: false,
        })
    })
    .expect("idempotent response");
    assert_eq!(repeat.status, 200);
    let repeat_json: serde_json::Value = serde_json::from_slice(&repeat.body).expect("json");
    assert_eq!(repeat_json["result"], json["result"]);
}

#[test]
fn publish_maps_verification_conflict_and_store_refusals_to_exact_statuses() {
    let platform = identify(Some("soma-platform")).expect("platform tenant");
    let body = br#"{"reference":"custom/my-template:v1","bundle_path":"/tmp/bundle"}"#;

    let cases = [
        (
            PublishPreparedError::VerificationFailed("tampered blob".to_owned()),
            422,
            "verification_failed",
        ),
        (
            PublishPreparedError::ReferenceConflict {
                reference: "custom/my-template:v1".to_owned(),
                existing_generation_id: format!("sha256:{}", "1".repeat(64)),
                requested_generation_id: format!("sha256:{}", "2".repeat(64)),
            },
            409,
            "reference_conflict",
        ),
        (
            PublishPreparedError::AmbiguousReference("two entries".to_owned()),
            409,
            "ambiguous_reference",
        ),
        (
            PublishPreparedError::StoreUnavailable("io error".to_owned()),
            503,
            "prepared_store_unreadable",
        ),
        (
            PublishPreparedError::CompilerUnavailable("no kernel".to_owned()),
            503,
            "compiler_unavailable",
        ),
        (
            PublishPreparedError::CompileFailed("mkfs failed".to_owned()),
            422,
            "compile_failed",
        ),
    ];

    for (error, expected_status, expected_code) in cases {
        let response = publish_with("prepared.publish", body, &platform, |_| Err(error))
            .expect("structured refusal response");
        assert_eq!(response.status, expected_status);
        let json: serde_json::Value = serde_json::from_slice(&response.body).expect("json");
        assert_eq!(json["error"]["code"], expected_code);
        assert!(json["result"]["reason"].is_string());
    }
}

#[test]
fn non_platform_tenant_is_refused_before_publisher_runs() {
    let tenant = identify(Some("wl-tenant-a")).expect("tenant");
    let body = br#"{"reference":"custom/my-template:v1","bundle_path":"/tmp/bundle"}"#;
    let error = publish_with("prepared.publish", body, &tenant, |_| {
        panic!("publisher must never be invoked for non-platform callers")
    })
    .expect_err("must refuse non-platform caller");
    assert_eq!(error.status(), 403);
    assert_eq!(error.body().code, "platform_only");
}
