//! What a write does with a host file that has no size and no end.

#![cfg(unix)]

use std::{fs, io::Write as _, process::Command, thread};

#[test]
fn a_pipe_that_does_not_end_is_refused_once_the_limit_is_passed() {
    refused_at(
        soma::MAX_FILE_BYTES,
        &["file", "write", "/tmp/a", "--content-file"],
    );
}

#[test]
fn a_pipe_that_does_not_end_is_not_typed_at_a_terminal() {
    refused_at(soma::MAX_PTY_CHUNK_BYTES, &["pty", "write", "--input-file"]);
}

/// Gives `command` a pipe with far more than `limit` bytes as its last argument.
fn refused_at(limit: usize, command: &[&str]) {
    // What a pipe and the block being written hold is taken without being read.
    let held = 256 * 1024;
    let name = format!("soma-cli-endless-{}-{}", command[0], std::process::id());
    let pipe = std::env::temp_dir().join(name);
    let made = Command::new("mkfifo").arg(&pipe).status().expect("mkfifo");
    assert!(made.success());
    // Stands for an endless one, and ends so that a write that reads it all fails this test too.
    let writer = thread::spawn({
        let pipe = pipe.clone();
        move || {
            let mut into = fs::OpenOptions::new().write(true).open(pipe).expect("pipe");
            let block = vec![0_u8; 64 * 1024];
            let mut taken = 0;
            while taken < 8 * (limit + held) && into.write_all(&block).is_ok() {
                taken += block.len();
            }
            taken
        }
    });

    let output = Command::new(env!("CARGO_BIN_EXE_soma"))
        .arg("machine")
        .args(command)
        .arg(&pipe)
        .args(["--instance-id", "0123456789abcdef0123456789abcdef"])
        .output()
        .expect("execute soma");
    let _ = fs::remove_file(&pipe);

    let told = String::from_utf8(output.stderr).expect("UTF-8");
    assert!(told.starts_with("soma: invalid_input: "), "{told}");
    assert_eq!(output.status.code(), Some(65));
    let taken = writer.join().expect("writer");
    assert!(taken < 2 * limit + held, "it read {taken} bytes");
}
