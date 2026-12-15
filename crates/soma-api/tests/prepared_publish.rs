//! The prepared Generation publish route: platform-only authorization, framing bounds, request
//! validation, and method enforcement on any host.

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use soma_api::http::request::{MAX_BODY_BYTES, Request};
use support::{FakeFacade, Mode, anonymous, as_tenant, call};

const PUBLISH: &str = "/v1/prepared/generations";
const PLATFORM: &str = "soma-platform";

#[test]
fn non_platform_callers_are_refused_with_403_and_anonymous_with_401() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let body = r#"{"reference":"custom/template:v1","bundle_path":"/tmp/bundle"}"#;

    let (status, _) = call(&mut facade, &anonymous("POST", PUBLISH, body));
    assert_eq!(status, 401, "an unidentified caller is refused");

    for tenant in ["wl-desktop-proof", "wl-edge-other", "operator"] {
        let (status, answer) = call(&mut facade, &as_tenant(tenant, "POST", PUBLISH, body));
        assert_eq!(status, 403, "{tenant}: {answer}");
        assert_eq!(answer["operation"], "prepared.publish");
        assert_eq!(answer["error"]["code"], "platform_only");
    }
    assert!(facade.calls.is_empty(), "refused requests touch no sandbox");
}

#[test]
fn only_post_is_accepted_on_prepared_generations() {
    for method in ["GET", "PUT", "DELETE", "PATCH"] {
        let mut facade = FakeFacade::new(Mode::Succeed);
        let (status, answer) = call(&mut facade, &as_tenant(PLATFORM, method, PUBLISH, ""));
        assert_eq!(status, 405, "{method}");
        assert_eq!(answer["error"]["code"], "method_not_allowed");
    }
}

#[test]
fn malformed_json_and_unknown_fields_are_refused_with_400() {
    for body in [
        "",
        "not json",
        "{}",
        r#"{"reference":"custom/tpl:v1","bundle_path":"/tmp/a","surprise":true}"#,
        r#"{"reference":123,"bundle_path":"/tmp/a"}"#,
    ] {
        let mut facade = FakeFacade::new(Mode::Succeed);
        let (status, answer) = call(&mut facade, &as_tenant(PLATFORM, "POST", PUBLISH, body));
        assert_eq!(status, 400, "{body}: {answer}");
        assert_eq!(answer["operation"], "prepared.publish");
        assert_eq!(answer["error"]["code"], "invalid_input", "{body}");
    }
}

#[test]
fn oversized_request_body_is_refused_with_413_before_allocation() {
    let raw = format!(
        "POST {PUBLISH} HTTP/1.1\r\nhost: localhost\r\nx-soma-tenant: {PLATFORM}\r\n\
         content-length: {}\r\n\r\n",
        MAX_BODY_BYTES + 1
    );
    let mut reader = std::io::Cursor::new(raw.into_bytes());
    let error = Request::read_from(&mut reader).expect_err("oversized body must refuse");
    assert_eq!(error.status(), 413);
    assert_eq!(error.body().code, "body_limit");
}

#[test]
fn invalid_references_and_sources_are_refused_with_422() {
    for bad_ref in [
        "",
        "../escape:1",
        "foo/../bar:1",
        "/abs/path:1",
        "has space:1",
        "bad\\nref:1",
        "custom/tpl@sha256:nothex",
    ] {
        let body = format!(r#"{{"reference":"{bad_ref}","bundle_path":"/tmp/bundle"}}"#);
        let mut facade = FakeFacade::new(Mode::Succeed);
        let (status, answer) = call(&mut facade, &as_tenant(PLATFORM, "POST", PUBLISH, &body));
        assert_eq!(status, 422, "{bad_ref}: {answer}");
        assert_eq!(answer["operation"], "prepared.publish");
        assert_eq!(answer["error"]["code"], "invalid_reference", "{bad_ref}");
        assert!(answer["result"]["reason"].is_string());
    }

    for body in [
        r#"{"reference":"custom/tpl:v1"}"#,
        r#"{"reference":"custom/tpl:v1","bundle_path":"/a","rootfs_tar_path":"/b.tar"}"#,
        r#"{"reference":"custom/tpl:v1","bundle_path":"/a","memory_mib":1024}"#,
        r#"{"reference":"custom/tpl:v1","bundle_archive_base64":"!!!bad!!!"}"#,
        r#"{"reference":"custom/tpl:v1","bundle_path":"/a","generation_id":"not-a-digest"}"#,
    ] {
        let mut facade = FakeFacade::new(Mode::Succeed);
        let (status, answer) = call(&mut facade, &as_tenant(PLATFORM, "POST", PUBLISH, body));
        assert_eq!(status, 422, "{body}: {answer}");
        assert_eq!(answer["error"]["code"], "invalid_source", "{body}");
        assert!(answer["result"]["reason"].is_string());
    }
}

#[test]
fn platform_publish_without_configured_prepared_store_refuses_with_501() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let body = r#"{"reference":"custom/tpl:v1","bundle_path":"/tmp/bundle"}"#;
    let (status, answer) = call(&mut facade, &as_tenant(PLATFORM, "POST", PUBLISH, body));

    assert_eq!(status, 501, "{answer}");
    assert_eq!(answer["operation"], "prepared.publish");
    assert_eq!(answer["error"]["code"], "prepared_store_unavailable");
}
