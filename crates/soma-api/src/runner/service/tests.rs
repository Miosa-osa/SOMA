use super::{
    params::CreateParams,
    routing::{Forward, Route, route},
};
use crate::http::request::Method;
use crate::runner::config::{LargeShape, LaunchConfig};

pub(super) fn shape() -> soma::MachineShape {
    soma::MachineShape::new(1, 512, 2_048).expect("valid shape")
}

/// A launch configuration that serves exactly the one shape, as every runner did before the
/// large size existed.
pub(super) fn launch() -> LaunchConfig {
    LaunchConfig {
        image: "docker.io/library/node:22".into(),
        image_generations: std::collections::BTreeMap::new(),
        shape: shape(),
        small: None,
        medium: None,
        large: None,
        template_id: "miosa-sandbox-soma".into(),
        default_timeout_seconds: 300,
        public_egress: false,
        allow_unrestricted_egress: false,
        ephemeral_writeback: true,
        huge_pages: false,
        cpu_tier: None,
    }
}

/// The same runner, with the large shape configured.
pub(super) fn launch_serving_large() -> LaunchConfig {
    LaunchConfig {
        large: Some(LargeShape {
            image: None,
            vcpu_count: 8,
            memory_mib: 16 * 1024,
            storage_mib: 20 * 1024,
            public_egress: true,
        }),
        ..launch()
    }
}

#[test]
fn routes_only_the_contract_paths() {
    let id = "3f2504e0-4f89-41d3-9a0c-0305e82c3301";
    assert_eq!(
        route(&http::Method::POST, "/api/v1/sandboxes"),
        Route::Create
    );
    assert_eq!(
        route(&http::Method::POST, &format!("/api/v1/sandboxes/{id}/exec")),
        Route::Exec(id)
    );
    assert_eq!(
        route(&http::Method::DELETE, &format!("/api/v1/sandboxes/{id}")),
        Route::Destroy(id)
    );
    assert_eq!(route(&http::Method::GET, "/healthz"), Route::Health);
    assert_eq!(route(&http::Method::GET, "/api/v1/sandboxes"), Route::List);
    assert_eq!(
        route(&http::Method::PATCH, &format!("/api/v1/sandboxes/{id}")),
        Route::Extend(id)
    );
    assert_eq!(
        route(&http::Method::GET, &format!("/api/v1/sandboxes/{id}")),
        Route::Get(id)
    );
    assert_eq!(
        route(
            &http::Method::POST,
            &format!("/api/v1/sandboxes/{id}/pause")
        ),
        Route::Pause(id)
    );
    assert_eq!(
        route(
            &http::Method::POST,
            &format!("/api/v1/sandboxes/{id}/resume")
        ),
        Route::Resume(id)
    );
    assert_eq!(
        route(
            &http::Method::POST,
            &format!("/api/v1/sandboxes/{id}/checkpoints")
        ),
        Route::Checkpoint(id)
    );
    assert_eq!(
        route(
            &http::Method::DELETE,
            "/api/v1/checkpoints/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ),
        Route::DeleteCheckpoint("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    for (method, suffix, internal) in [
        (http::Method::POST, "/stop", Method::Post),
        (http::Method::POST, "/filesystem/read", Method::Post),
        (http::Method::POST, "/terminal/open", Method::Post),
    ] {
        assert_eq!(
            route(&method, &format!("/api/v1/sandboxes/{id}{suffix}")),
            Route::Forward(Forward {
                id,
                method: internal,
                suffix
            }),
            "{method} {suffix}"
        );
    }
    for (method, path) in [
        (http::Method::POST, "/api/v1/sandboxes/"),
        (http::Method::POST, "/api/v1/sandboxesx"),
        (
            http::Method::POST,
            &format!("/api/v1/sandboxes/{id}/commands") as &str,
        ),
        (
            http::Method::POST,
            &format!("/api/v1/sandboxes/{id}/filesystem/"),
        ),
        (http::Method::GET, &format!("/api/v1/sandboxes/{id}/stop")),
        (http::Method::POST, "/healthz"),
        (http::Method::GET, "/"),
    ] {
        assert_eq!(route(&method, path), Route::NotFound, "{method} {path}");
    }
}

#[test]
fn a_bare_create_is_accepted_with_defaults() {
    let parsed = CreateParams::parse(
        br#"{"size":"xs","wait":true,"response_format":"compact","persistent":false,"runtime_profile":"soma","project_id":"11111111-1111-4111-8111-111111111111","metadata":{}}"#,
        3_600,
        &launch(),
        true,
    )
    .expect("accepted");

    assert_eq!(
        parsed.project_id.as_deref(),
        Some("11111111-1111-4111-8111-111111111111")
    );
    assert_eq!(parsed.timeout_seconds, 3_600);
    assert_eq!(
        CreateParams::parse(br#"{"timeout":0}"#, 3_600, &launch(), true)
            .expect("0 is no idle timeout")
            .timeout_seconds,
        0
    );
    assert_eq!(
        CreateParams::parse(b"", 3_600, &launch(), true)
            .expect("empty body")
            .timeout_seconds,
        3_600
    );
    assert_eq!(
        CreateParams::parse(
            br#"{"timeout_sec":60,"cpu_count":1,"memory_mb":512}"#,
            3_600,
            &launch(),
            true
        )
        .expect("matching shape")
        .timeout_seconds,
        60
    );
}

#[test]
fn a_create_the_fast_lane_would_not_serve_is_refused() {
    for body in [
        r#"{"template_id":"node"}"#,
        r#"{"image":"python:3"}"#,
        r#"{"size":"m"}"#,
        r#"{"persistent":true}"#,
        r#"{"persistent":"1"}"#,
        r#"{"auto_start":true}"#,
        r#"{"runtime_profile":"firecracker"}"#,
        r#"{"env":{"A":"1"}}"#,
        r#"{"cpu_count":4}"#,
        r#"{"timeout_sec":86401}"#,
        r#"{"timeout":-1}"#,
        r#"{"timeout_sec":"60"}"#,
        r#"{"project_id":7}"#,
        r#"{"project_id":"my-app"}"#,
        "[1]",
        "not json",
    ] {
        assert!(
            CreateParams::parse(body.as_bytes(), 3_600, &launch(), true).is_err(),
            "{body} must be refused"
        );
    }
    assert!(
        CreateParams::parse(
            br#"{"env":{},"name":"","snapshot_id":null}"#,
            3_600,
            &launch(),
            true
        )
        .is_ok()
    );
}

#[test]
fn a_create_field_the_platform_does_not_define_is_refused_by_name() {
    let error = CreateParams::parse(
        br#"{"size":"xs","runtime_profil":"soma"}"#,
        3_600,
        &launch(),
        true,
    )
    .expect_err("a typo must be refused");
    assert_eq!(error.status, 400);
    assert_eq!(error.code, "INVALID_PARAM");
    assert!(
        error.message.contains("runtime_profil"),
        "the answer names the field: {}",
        error.message
    );
    assert_eq!(
        error.details,
        Some(serde_json::json!({"field": "runtime_profil"}))
    );

    for body in [
        r#"{"listn":"0.0.0.0:443"}"#,
        r#"{"snapshotid":"s"}"#,
        r#"{"metadata":"x","typo":1}"#,
    ] {
        assert_eq!(
            CreateParams::parse(body.as_bytes(), 3_600, &launch(), true)
                .map_err(|error| error.code),
            Err("INVALID_PARAM"),
            "{body} must be refused"
        );
    }
}

#[test]
fn every_field_the_platform_defines_is_still_accepted() {
    for body in [
        r#"{"project_id":"11111111-1111-4111-8111-111111111111","timeout_sec":60,"region":"","tags":{},"metadata":{},"disk_size_mb":null,"idle_timeout_sec":0,"workspace_id":null,"agent_runtime_profile_id":null,"revision":null,"workdir":null}"#,
        r#"{"size":"xs","wait":true,"response_format":"compact","persistent":false,"runtime_profile":"soma","timeout":0,"cpu_count":1,"memory_mb":512,"auto_start":false}"#,
    ] {
        assert!(
            CreateParams::parse(body.as_bytes(), 3_600, &launch(), true).is_ok(),
            "{body} must be accepted"
        );
    }
}

#[test]
fn a_create_carrying_a_working_directory_is_refused() {
    // Contract C2 lists a create with `cwd` among the requests the runner does not serve.
    assert_eq!(
        CreateParams::parse(br#"{"cwd":"/workspace"}"#, 3_600, &launch(), true)
            .map_err(|error| error.code),
        Err("RUNNER_UNSUPPORTED_REQUEST")
    );
    assert!(CreateParams::parse(br#"{"cwd":null}"#, 3_600, &launch(), true).is_ok());
}

#[test]
fn create_params_preserve_all_cpu_tiers_and_reject_invalid_values() {
    let omitted = CreateParams::parse(b"{}", 3_600, &launch(), true).expect("omitted");
    assert_eq!(omitted.cpu_tier, None);

    let shared =
        CreateParams::parse(br#"{"cpu_tier":"shared"}"#, 3_600, &launch(), true).expect("shared");
    assert_eq!(shared.cpu_tier, Some(soma::CpuTier::Shared));

    let dedicated = CreateParams::parse(br#"{"cpu_tier":"dedicated"}"#, 3_600, &launch(), true)
        .expect("dedicated");
    assert_eq!(dedicated.cpu_tier, Some(soma::CpuTier::Dedicated));

    let eco = CreateParams::parse(br#"{"cpu_tier":"eco"}"#, 3_600, &launch(), true).expect("eco");
    assert_eq!(eco.cpu_tier, Some(soma::CpuTier::Eco));
    assert!(!eco.cpu_tier.expect("eco").is_dedicated());

    for bad in [br#"{"cpu_tier":"bogus"}"#.as_slice(), br#"{"cpu_tier":42}"#] {
        let err = CreateParams::parse(bad, 3_600, &launch(), true).expect_err("invalid cpu_tier");
        assert_eq!(err.status, 400);
        assert_eq!(err.code, "INVALID_PARAM");
        assert_eq!(
            err.message,
            "cpu_tier must be \"shared\", \"dedicated\", or \"eco\""
        );
    }
}
