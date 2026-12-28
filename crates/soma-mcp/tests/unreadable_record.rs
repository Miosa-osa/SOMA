//! What `soma_list` answers when one sandbox's record on disk is damaged.

#![cfg(unix)]

use std::{
    fs,
    io::{BufRead as _, BufReader, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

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

/// Calls one tool of the server started over `root` and returns its result.
fn call(root: &Path, tool: &str) -> Value {
    let path = std::env::var("PATH").expect("PATH");
    let mut child = Command::new(env!("CARGO_BIN_EXE_soma-mcp"))
        .args(["--backend", "docker", "--state-root"])
        .arg(root.join("state"))
        .env("PATH", format!("{}:{path}", root.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start soma-mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut send = |message: Value| writeln!(stdin, "{message}").expect("send");
    let mut answer = || -> Value {
        let line = lines.next().expect("an answer").expect("a line");
        serde_json::from_str(&line).expect("JSON")
    };
    send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        }}),
    );
    answer();
    send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    send(
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": tool, "arguments": {},
        }}),
    );
    let mut result = answer();
    drop(stdin);
    child.wait().expect("the server ends");
    result["result"].take()
}

#[test]
fn a_damaged_record_is_named_and_does_not_hide_the_other_sandboxes() {
    let root = std::env::temp_dir().join(format!("soma-mcp-unreadable-{}", std::process::id()));
    install(&root);

    let answer = call(&root, "soma_list");
    let _ = fs::remove_dir_all(&root);

    assert_eq!(answer["isError"], false, "{answer}");
    let listed = &answer["structuredContent"]["result"];
    assert_eq!(listed["count"], 0);
    assert_eq!(listed["unreadable"][0]["instance_id"], INSTANCE);
    assert!(listed["unreadable"][0]["reason"].is_string());
}
