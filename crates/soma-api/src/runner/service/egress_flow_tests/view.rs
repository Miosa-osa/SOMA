//! What the network read says of a sandbox no window was opened for.

use std::sync::Arc;

use super::{Engine, call, created_id, network, runner};

/// An unrestricted sandbox resolves names, and the read said that it does not.
#[tokio::test]
async fn an_unrestricted_sandbox_is_shown_with_name_resolution() {
    let engine = Arc::new(Engine::default());
    let mut runner = runner(&engine, r#""*""#, "null");
    Arc::get_mut(&mut runner.config)
        .expect("one owner")
        .launch
        .allow_unrestricted_egress = true;
    for (egress, dns) in [("denied", false), ("unrestricted", true)] {
        let body = format!(r#"{{"network":{{"egress":"{egress}"}}}}"#);
        let created = call(&runner, http::Method::POST, "/api/v1/sandboxes", &body).await;
        assert_eq!(created.status, 201);
        let view = network(&runner, &created_id(&created)).await;
        assert_eq!(
            view["current"],
            serde_json::json!({"egress": egress, "dns": dns})
        );
    }
}
