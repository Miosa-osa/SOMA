//! API-key scopes on the runner: a key does here what its scopes let it do on the platform.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use crate::runner::{
    keys::tests::{TENANT, TOKEN, event, hash_of},
    service::{
        Runner,
        flow_tests::{Engine, call, created_id, runner},
    },
};

/// Publishes the test key again with the given `scopes` value.
fn scope(runner: &Runner, seq: u64, scopes: &str) {
    runner
        .keys()
        .apply(
            &event(&format!(
                r#"{{"seq":{seq},"kind":"key_upsert","key_hash":"{}","key_id":"k-1","tenant_id":"{TENANT}","user_id":null,"projects":"*","scopes":{scopes},"rate_per_s":null}}"#,
                hash_of(TOKEN)
            )),
            Instant::now(),
        )
        .expect("applies");
}

/// A key minted only to create sandboxes creates them and does nothing else: it runs no
/// command, alone or inside a create, reads nothing and destroys nothing.
#[tokio::test]
async fn a_create_only_key_cannot_exec_read_or_destroy() {
    let engine = Arc::new(Engine::default());
    let runner = runner(&engine, r#""*""#, "null");
    scope(&runner, 3, r#"["sandboxes:create"]"#);

    let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", "").await;
    assert_eq!(created.status, 201, "the key's own scope still creates");
    let sandbox = format!("/api/v1/sandboxes/{}", created_id(&created));

    for (method, path, body, required) in [
        (
            http::Method::POST,
            format!("{sandbox}/exec"),
            r#"{"command":"true"}"#,
            "sandboxes:exec",
        ),
        (
            http::Method::POST,
            "/api/v1/sandboxes".to_owned(),
            r#"{"run":{"command":"true"}}"#,
            "sandboxes:exec",
        ),
        (
            http::Method::GET,
            format!("{sandbox}/fs/read?path=/etc/hostname"),
            "",
            "sandboxes:read",
        ),
        (
            http::Method::GET,
            "/api/v1/sandboxes".to_owned(),
            "",
            "sandboxes:read",
        ),
        (http::Method::DELETE, sandbox.clone(), "", "sandboxes:write"),
    ] {
        let refused = call(&runner, method.clone(), &path, body).await;
        assert_eq!(refused.status, 403, "{method} {path}");
        let answer: serde_json::Value = serde_json::from_slice(&refused.body).expect("JSON");
        assert_eq!(answer["error"]["code"], "FORBIDDEN", "{method} {path}");
        assert_eq!(
            answer["error"]["details"]["required_scope"], required,
            "{method} {path}"
        );
    }
    assert_eq!(engine.execs.load(Ordering::SeqCst), 0);
    assert_eq!(engine.destroys.load(Ordering::SeqCst), 0);
    assert_eq!(
        engine.launches.load(Ordering::SeqCst),
        1,
        "the refused create launched nothing"
    );

    // The broader scope grants the narrower one, and a list that cannot be read grants nothing.
    scope(&runner, 4, r#"["sandboxes:*"]"#);
    let destroyed = call(&runner, http::Method::DELETE, &sandbox, "").await;
    assert_eq!(destroyed.status, 200);
    scope(&runner, 5, r#""sandboxes:*""#);
    let refused = call(&runner, http::Method::POST, "/api/v1/sandboxes", "").await;
    assert_eq!(
        refused.status, 403,
        "a scope list that is not a list grants nothing"
    );
}
