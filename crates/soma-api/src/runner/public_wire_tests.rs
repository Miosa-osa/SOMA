use super::{
    Created, Destroyed, Executed, ExecutedData, MAX_REFUSAL_BYTES, NetworkEcho, PlatformError, Ran,
    create_unavailable, encode, health, misdirected, refusal,
};

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).expect("UTF-8")
}

#[test]
fn the_compact_create_body_is_the_fast_lane_bytes_plus_runner_url_and_create_ms() {
    let body = encode(&Created {
        cpu_count: 1,
        create_ms: 42,
        created_at: "2026-10-02T17:04:05.123456Z",
        deletion_pending: false,
        id: "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
        memory_mb: 512,
        name: None,
        network: None,
        run: None,
        runner_url: "https://3.run-us.miosa.ai",
        slug: "3f2504e0",
        state: "running",
        template_id: "miosa-sandbox-soma",
        timeout_sec: 3600,
    });

    assert_eq!(
        text(&body),
        r#"{"cpu_count":1,"create_ms":42,"created_at":"2026-10-02T17:04:05.123456Z","deletion_pending":false,"id":"3f2504e0-4f89-41d3-9a0c-0305e82c3301","memory_mb":512,"name":null,"runner_url":"https://3.run-us.miosa.ai","slug":"3f2504e0","state":"running","template_id":"miosa-sandbox-soma","timeout_sec":3600}"#
    );
}

#[test]
fn a_create_and_run_body_is_the_compact_create_body_plus_its_run_object() {
    let ran = Ran {
        duration_ms: 41,
        error: None,
        exit_code: Some(0),
        stderr: "",
        stdout: "v22.23.2\n",
    };
    let body = encode(&Created {
        cpu_count: 1,
        create_ms: 63,
        created_at: "2026-10-02T17:04:05.123456Z",
        deletion_pending: false,
        id: "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
        memory_mb: 512,
        name: None,
        network: None,
        run: Some(&ran),
        runner_url: "https://3.run-us.miosa.ai",
        slug: "3f2504e0",
        state: "running",
        template_id: "miosa-sandbox-soma",
        timeout_sec: 3600,
    });

    // The `run` key sorts between `name` and `runner_url`, where the platform's own
    // alphabetical rendering would put it, and adds nothing else to the body.
    assert_eq!(
        text(&body),
        r#"{"cpu_count":1,"create_ms":63,"created_at":"2026-10-02T17:04:05.123456Z","deletion_pending":false,"id":"3f2504e0-4f89-41d3-9a0c-0305e82c3301","memory_mb":512,"name":null,"run":{"duration_ms":41,"error":null,"exit_code":0,"stderr":"","stdout":"v22.23.2\n"},"runner_url":"https://3.run-us.miosa.ai","slug":"3f2504e0","state":"running","template_id":"miosa-sandbox-soma","timeout_sec":3600}"#
    );

    // A command that produced no result carries the exec endpoint's own error object, and says
    // there was no result of its own.
    let stopped = Ran {
        duration_ms: 30_000,
        error: Some(serde_json::json!({"code":"EXEC_TIMEOUT","retryable":false})),
        exit_code: None,
        stderr: "",
        stdout: "",
    };
    assert_eq!(
        text(&encode(&stopped)),
        r#"{"duration_ms":30000,"error":{"code":"EXEC_TIMEOUT","retryable":false},"exit_code":null,"stderr":"","stdout":""}"#
    );
}

#[test]
fn the_exec_and_destroy_bodies_match_the_fast_lane_bytes() {
    let exec = encode(&Executed {
        data: ExecutedData {
            exit_code: 0,
            stderr: "",
            stdout: "v22.23.2\n",
        },
    });
    assert_eq!(
        text(&exec),
        r#"{"data":{"exit_code":0,"stderr":"","stdout":"v22.23.2\n"}}"#
    );

    let destroyed = encode(&Destroyed {
        cpu_ms: None,
        lifetime_ms: 1234,
        id: "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
        mem_peak_bytes: None,
        operation_id: None,
        state: "destroyed",
        total_runtime_sec: None,
    });
    assert_eq!(
        text(&destroyed),
        r#"{"cpu_ms":null,"id":"3f2504e0-4f89-41d3-9a0c-0305e82c3301","lifetime_ms":1234,"mem_peak_bytes":null,"operation_id":null,"state":"destroyed","total_runtime_sec":null}"#
    );
}

#[test]
fn platform_errors_render_like_web_api_error() {
    assert_eq!(
        text(&PlatformError::sandbox_not_found().body()),
        r#"{"error":{"code":"NOT_FOUND","message":"sandbox not found","retryable":false},"ok":false}"#
    );
    assert_eq!(
        text(&PlatformError::missing_command().body()),
        r#"{"error":{"code":"MISSING_PARAM","details":{"field":"command"},"message":"missing required parameter: command","retryable":false},"ok":false}"#
    );
    assert_eq!(
        text(&PlatformError::destroy_busy().body()),
        r#"{"error":{"code":"SANDBOX_BUSY","message":"Another lifecycle operation is in progress for this sandbox","retry_after_ms":200,"retryable":true},"ok":false}"#
    );
    assert_eq!(
        text(&create_unavailable()),
        r#"{"error":{"code":"SOMA_FAST_LANE_UNAVAILABLE","message":"The SOMA fast lane could not claim a prepared sandbox right now. Retry in a moment.","retry_after":1,"retryable":true}}"#
    );
}

#[test]
fn runner_refusals_match_contract_c2() {
    assert_eq!(
        text(&refusal("unauthorized")),
        r#"{"error":"unauthorized"}"#
    );
    assert_eq!(
        text(&misdirected("https://a.run-us.miosa.ai")),
        r#"{"error":"misdirected","runner_url":"https://a.run-us.miosa.ai"}"#
    );
    assert_eq!(
        text(&health('3', 1200, Some(18), Some(7))),
        r#"{"ok":true,"tag":"3","feed_age_ms":1200,"pool_ready":18,"state_records":7}"#
    );
    assert_eq!(
        text(&health('3', 1200, None, None)),
        r#"{"ok":true,"tag":"3","feed_age_ms":1200,"pool_ready":null,"state_records":null}"#
    );
}

#[test]
fn a_create_that_named_a_network_echoes_it_and_one_that_did_not_is_unchanged() {
    let plain = |network| {
        String::from_utf8(encode(&Created {
            cpu_count: 1,
            create_ms: 1,
            created_at: "2026-10-02T17:04:05.123456Z",
            deletion_pending: false,
            id: "3f2504e0-4f89-41d3-9a0c-0305e82c3301",
            memory_mb: 512,
            name: None,
            network,
            run: None,
            runner_url: "https://3.run-us.miosa.ai",
            slug: "3f2504e0",
            state: "running",
            template_id: "miosa-sandbox-soma",
            timeout_sec: 300,
        }))
        .expect("utf8")
    };
    assert!(!plain(None).contains("network"));
    assert!(
        plain(Some(NetworkEcho {
            egress: "denied",
            windowed: None
        }))
        .contains(r#""network":{"egress":"denied"}"#)
    );
    assert!(
        plain(Some(NetworkEcho {
            egress: "denied",
            windowed: Some(true)
        }))
        .contains(r#""network":{"egress":"denied","windowed":true}"#)
    );
}

/// Each text of a refusal is cut, and what many of them come to is bounded as well.
#[test]
fn a_refusal_is_short_whatever_it_is_told_to_say() {
    let control = "\u{1}".repeat(1 << 16);
    let refused = PlatformError::new(400, "INVALID_PARAM", &control, false);
    let one = refused
        .clone()
        .with_details(serde_json::json!({"field": control}));
    let body = one.body();
    assert!(body.len() <= MAX_REFUSAL_BYTES, "{} bytes", body.len());
    assert!(String::from_utf8(body).expect("text").contains("field"));

    let many = refused
        .clone()
        .with_details(serde_json::json!({"fields": vec![&control; 100], control.clone(): 1}));
    assert_eq!(many.body(), refused.body());
}
