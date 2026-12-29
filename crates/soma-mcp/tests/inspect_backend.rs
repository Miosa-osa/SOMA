//! Which backend `soma_inspect` names for a sandbox.

#![cfg(unix)]

use std::fs;

use serde_json::json;

mod support;

#[test]
fn an_inspect_that_leaves_the_backend_open_is_told_the_one_that_runs_the_sandbox() {
    let root = std::env::temp_dir().join(format!("soma-mcp-inspect-{}", std::process::id()));
    support::install(&root);
    let sandbox = "0123456789abcdef0123456789abcdef";
    let launch = json!({"image": "alpine:3", "instance_id": sandbox});

    let launched = support::call(&root, "soma_launch", &launch);
    let inspected = support::call(&root, "soma_inspect", &json!({"instance_id": sandbox}));
    let _ = fs::remove_dir_all(&root);

    assert_eq!(launched["isError"], false, "{launched}");
    assert_eq!(inspected["isError"], false, "{inspected}");
    let result = &inspected["structuredContent"]["result"];
    assert_eq!(result["backend"], "docker");
}
