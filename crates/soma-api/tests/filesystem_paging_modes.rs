//! The filesystem route fields of API 1.18: a listing offset, a directory mode, and an atomic
//! write (ADR 0087).

#[allow(
    dead_code,
    reason = "each integration test uses a subset of the shared fixtures"
)]
mod support;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use support::{FIXTURE_INSTANCE_ID, FakeFacade, Mode, call, identified};

fn post(facade: &mut FakeFacade, operation: &str, body: &str) -> (u16, serde_json::Value) {
    let request = identified(
        "POST",
        &format!("/v1/sandboxes/{FIXTURE_INSTANCE_ID}/filesystem/{operation}"),
        body,
    );
    call(facade, &request)
}

/// What the body of one filesystem route asks the engine for.
fn asked(operation: soma_api::FilesystemOperation, body: &str) -> soma::FileOperation {
    let instance = soma::InstanceId::new(FIXTURE_INSTANCE_ID).expect("an instance");
    serde_json::from_str::<soma_api::FilesystemBody>(body)
        .expect("a body")
        .into_facade(instance, operation)
        .expect("a request")
        .operation()
        .clone()
}

#[test]
fn a_large_directory_is_read_to_its_end_by_following_next_offset() {
    let mut facade = FakeFacade::new(Mode::Succeed);
    let encoded = STANDARD.encode(b"x");
    for name in ["a", "b", "c"] {
        post(
            &mut facade,
            "write",
            &format!(r#"{{"path":"/paged/dir/{name}","content":"{encoded}"}}"#),
        );
    }

    let (status, first) = post(&mut facade, "list", r#"{"path":"/paged/dir"}"#);
    assert_eq!(status, 200);
    assert_eq!(first["result"]["entries"].as_array().map(Vec::len), Some(2));
    assert_eq!(first["result"]["more_entries"], true);
    assert_eq!(first["result"]["next_offset"], 2);

    let (status, rest) = post(&mut facade, "list", r#"{"path":"/paged/dir","offset":2}"#);
    assert_eq!(status, 200, "a listing takes the offset the last one named");
    assert_eq!(rest["result"]["entries"].as_array().map(Vec::len), Some(1));
    assert_eq!(rest["result"]["more_entries"], false);
    assert!(rest["result"]["next_offset"].is_null());

    let (status, _) = post(
        &mut facade,
        "list",
        r#"{"path":"/paged/dir","offset":4294967296}"#,
    );
    assert_eq!(status, 400);
}

#[test]
fn a_mkdir_carries_its_mode_and_whether_it_may_make_parents() {
    use soma::FileOperation;
    use soma_api::FilesystemOperation::MakeDirectory;

    assert_eq!(
        asked(MakeDirectory, r#"{"path":"/srv/secrets","mode":448}"#),
        FileOperation::MakeDirectoryWith {
            path: b"/srv/secrets".to_vec(),
            parents: true,
            mode: Some(0o700),
        }
    );
    // A call that states neither is the operation every worker already serves.
    assert_eq!(
        asked(MakeDirectory, r#"{"path":"/srv/secrets"}"#),
        FileOperation::MakeDirectory {
            path: b"/srv/secrets".to_vec()
        }
    );

    let mut facade = FakeFacade::new(Mode::Succeed);
    let (status, alone) = post(
        &mut facade,
        "mkdir",
        r#"{"path":"/missing/leaf","parents":false}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(alone["result"]["refusal"], "not_found");
    let (status, _) = post(&mut facade, "mkdir", r#"{"path":"/srv/s","mode":2048}"#);
    assert_eq!(status, 400);
    let (status, _) = post(
        &mut facade,
        "chmod",
        r#"{"path":"/f","mode":1,"parents":true}"#,
    );
    assert_eq!(status, 400);
}

#[test]
fn an_atomic_write_asks_for_a_replacement_and_a_plain_write_does_not() {
    use soma::FileOperation;
    use soma_api::FilesystemOperation::Write;

    let replaced = asked(
        Write,
        r#"{"path":"/etc/app.toml","content":"eA==","atomic":true}"#,
    );
    assert_eq!(
        replaced,
        FileOperation::Replace {
            path: b"/etc/app.toml".to_vec(),
            bytes: b"x".to_vec(),
        }
    );
    assert_eq!(replaced.name(), "write");
    for body in [
        r#"{"path":"/etc/app.toml","content":"eA=="}"#,
        r#"{"path":"/etc/app.toml","content":"eA==","atomic":false}"#,
    ] {
        assert!(matches!(asked(Write, body), FileOperation::Write { .. }));
    }

    let mut facade = FakeFacade::new(Mode::Succeed);
    let (status, written) = post(
        &mut facade,
        "write",
        r#"{"path":"/workspace/app.toml","content":"eA==","atomic":true}"#,
    );
    assert_eq!(status, 200);
    assert_eq!(written["result"]["operation"], "write");
    assert_eq!(written["result"]["byte_length"], 1);
    let (status, _) = post(&mut facade, "read", r#"{"path":"/f","atomic":true}"#);
    assert_eq!(status, 400);
}
