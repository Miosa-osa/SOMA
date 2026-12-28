//! What `soma_list` answers when one sandbox's record on disk is damaged.

#![cfg(unix)]

use std::fs;

use serde_json::json;

mod support;

const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn a_damaged_record_is_named_and_does_not_hide_the_other_sandboxes() {
    let root = std::env::temp_dir().join(format!("soma-mcp-unreadable-{}", std::process::id()));
    support::install(&root);
    let record = root.join("state").join(INSTANCE);
    fs::create_dir_all(&record).expect("record directory");
    fs::write(record.join("00000000000000000001.state"), "cut off").expect("record");

    let answer = support::call(&root, "soma_list", &json!({}));
    let _ = fs::remove_dir_all(&root);

    assert_eq!(answer["isError"], false, "{answer}");
    let listed = &answer["structuredContent"]["result"];
    assert_eq!(listed["count"], 0);
    assert_eq!(listed["unreadable"][0]["instance_id"], INSTANCE);
    assert!(listed["unreadable"][0]["reason"].is_string());
}
