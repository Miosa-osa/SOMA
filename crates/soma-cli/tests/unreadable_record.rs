//! What `soma list` says when one sandbox's record on disk is damaged.

#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Command, Output},
};

const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

/// Puts a `docker` that only says it is there, and one record that is not whole, into `root`.
fn install(root: &Path) {
    let record = root.join("state").join(INSTANCE);
    fs::create_dir_all(&record).expect("record directory");
    let docker = root.join("docker");
    fs::write(&docker, "#!/bin/sh\necho 1\n").expect("docker");
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).expect("executable");
    fs::write(record.join("00000000000000000001.state"), "cut off").expect("record");
}

fn list(root: &Path, format: &str) -> Output {
    let path = std::env::var("PATH").expect("PATH");
    Command::new(env!("CARGO_BIN_EXE_soma"))
        .args(["--backend", "docker", "--format", format, "--state-root"])
        .arg(root.join("state"))
        .args(["machine", "list"])
        .env("PATH", format!("{}:{path}", root.display()))
        .output()
        .expect("execute soma")
}

#[test]
fn a_damaged_record_is_named_and_does_not_hide_the_other_sandboxes() {
    let root = std::env::temp_dir().join(format!("soma-cli-unreadable-{}", std::process::id()));
    install(&root);

    let json = list(&root, "json");
    let human = list(&root, "human");
    let _ = fs::remove_dir_all(&root);

    assert_eq!(json.status.code(), Some(0));
    let body: serde_json::Value = serde_json::from_slice(&json.stdout).expect("JSON");
    assert_eq!(body["result"]["count"], 0);
    let unreadable = &body["result"]["unreadable"][0];
    assert_eq!(unreadable["instance_id"], INSTANCE);
    let reason = unreadable["reason"].as_str().expect("a reason");
    assert_eq!(human.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(human.stderr).expect("UTF-8"),
        format!("soma: the record of sandbox {INSTANCE} cannot be read: {reason}\n")
    );
}
