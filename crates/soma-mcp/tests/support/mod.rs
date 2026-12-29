//! The server's own binary over a state root and a stand-in for `docker`.

use std::{
    fs,
    io::{BufRead as _, BufReader, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

/// A `docker` that has every image and runs every container it is asked for.
const STAND_IN: &str = r#"#!/bin/sh
case "$1" in
version) echo 1 ;;
pull | create | start) ;;
image)
    echo "{\"Id\":\"sha256:feed\",\"Os\":\"linux\",\"Architecture\":\"$SOMA_TEST_ARCH\",\"RepoDigests\":[\"one@sha256:0000000000000000000000000000000000000000000000000000000000000000\"]}"
    ;;
ps) echo running ;;
*) exit 1 ;;
esac
"#;

/// Puts the stand-in into `root`.
pub fn install(root: &Path) {
    fs::create_dir_all(root).expect("directory");
    let docker = root.join("docker");
    fs::write(&docker, STAND_IN).expect("docker");
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).expect("executable");
}

/// Calls one tool of the server started over `root` and returns its result.
pub fn call(root: &Path, tool: &str, arguments: &Value) -> Value {
    let architecture = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let path = std::env::var("PATH").expect("PATH");
    let mut child = Command::new(env!("CARGO_BIN_EXE_soma-mcp"))
        .args(["--backend", "docker", "--state-root"])
        .arg(root.join("state"))
        .env("PATH", format!("{}:{path}", root.display()))
        .env("SOMA_TEST_ARCH", architecture)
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
            "name": tool, "arguments": arguments,
        }}),
    );
    let mut result = answer();
    drop(stdin);
    child.wait().expect("the server ends");
    result["result"].take()
}
