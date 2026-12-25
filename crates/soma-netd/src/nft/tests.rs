//! Containment gates for the broker's privileged tool seam.
//!
//! The fixtures are ordinary shell programs driven through the exact [`Invocation`] the
//! production `nft` and `conntrack` calls use, so a wedged tool is proved to end in a typed
//! failure inside the declared bound rather than to hang the single-threaded broker.

use std::{
    fs,
    os::unix::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use soma_supervise::{CAPTURE_LIMIT, Output, TERMINATION_GRACE};

use super::{DEADLINE, Invocation};
use crate::{Error, Tool};

const SHELL: &str = "/bin/sh";
const TEST_DEADLINE: Duration = Duration::from_millis(300);

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("soma-netd-tools-{}", std::process::id()));
    fs::create_dir_all(&directory).expect("scratch directory");
    directory.join(name)
}

fn shell<'a>(script: &'a [&'a str], deadline: Duration) -> Invocation<'a> {
    Invocation {
        tool: Tool::Nft,
        program: SHELL,
        arguments: script,
        deadline,
    }
}

/// Waits, bounded, for a recorded process identifier to disappear from `/proc`.
fn process_is_gone(pid_file: &Path) -> bool {
    let text = fs::read_to_string(pid_file).expect("the fixture recorded its descendant");
    let pid: u32 = text.trim().parse().expect("a numeric process identifier");
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if !Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_bounded_tool_reports_its_status_and_the_output_the_parsers_read() {
    let output = shell(&["-c", "echo table inet soma-x; exit 0"], DEADLINE)
        .run("")
        .expect("a bounded tool");

    assert!(output.succeeded());
    assert_eq!(output.stdout, b"table inet soma-x\n");

    let failed = shell(&["-c", "exit 3"], DEADLINE)
        .run("")
        .expect("a bounded tool");
    assert_eq!(failed.exit_code, Some(3));
    assert!(!failed.succeeded());
}

#[test]
fn a_tool_that_ignores_the_polite_signal_cannot_outlive_its_deadline() {
    let pid_file = scratch("stubborn.pid");
    let _ = fs::remove_file(&pid_file);
    let script = format!(
        "trap '' TERM; /bin/sleep 300 & echo $! > {}; while : ; do /bin/sleep 1; done",
        pid_file.to_string_lossy()
    );
    let started = Instant::now();

    let error = shell(&["-c", &script], TEST_DEADLINE)
        .run("")
        .expect_err("a wedged tool");

    assert_eq!(
        error,
        Error::Tool {
            tool: Tool::Nft,
            status: None
        }
    );
    assert!(
        started.elapsed() <= TEST_DEADLINE + TERMINATION_GRACE,
        "the broker waited {:?}, beyond the deadline plus the declared grace",
        started.elapsed()
    );
    assert!(
        process_is_gone(&pid_file),
        "a group member survived the force signal"
    );
}

#[test]
fn a_descendant_holding_the_pipes_cannot_wedge_the_broker() {
    let pid_file = scratch("descendant.pid");
    let _ = fs::remove_file(&pid_file);
    let script = format!(
        "/bin/sleep 300 & echo $! > {}; exit 0",
        pid_file.to_string_lossy()
    );
    let started = Instant::now();

    let output = shell(&["-c", &script], TEST_DEADLINE)
        .run("")
        .expect("the tool exited on its own");

    assert!(output.succeeded());
    assert!(
        started.elapsed() <= TEST_DEADLINE + TERMINATION_GRACE,
        "the broker waited {:?}, beyond the deadline plus the declared grace",
        started.elapsed()
    );
    assert!(
        process_is_gone(&pid_file),
        "a descendant survived the invocation that forked it"
    );
}

#[test]
fn a_ruleset_the_tool_refuses_to_read_is_the_operations_failure() {
    let ruleset = "add rule inet soma filter drop\n".repeat(200_000);
    assert!(ruleset.len() > 4 * 1024 * 1024);

    let error = shell(&["-c", "exit 0"], DEADLINE)
        .run(&ruleset)
        .expect_err("the tool closed its read end");

    assert_eq!(
        error,
        Error::Tool {
            tool: Tool::Nft,
            status: None
        }
    );
}

#[test]
fn a_tool_that_floods_its_output_is_terminated_rather_than_buffered() {
    let line = "table inet soma-flood".repeat(200);
    let started = Instant::now();

    let error = shell(
        &["-c", &format!("while : ; do echo {line}; done")],
        DEADLINE,
    )
    .run("")
    .expect_err("a flooding tool");

    assert_eq!(
        error,
        Error::Tool {
            tool: Tool::Nft,
            status: None
        }
    );
    assert!(
        started.elapsed() < DEADLINE,
        "the flood was drained to the deadline instead of terminating the group"
    );
    assert_eq!(CAPTURE_LIMIT, 64 * 1024);
}

#[test]
fn a_flush_that_prints_more_than_is_kept_still_succeeds() {
    let script = format!(
        "i=0; while [ $i -lt 2000 ]; do echo {}; i=$((i+1)); done; echo done >&2",
        "x".repeat(150)
    );

    let output = shell(&["-c", &script], DEADLINE)
        .run_silent()
        .expect("the amount of output is not a failure");

    assert!(output.succeeded());
    assert_eq!(output.stdout, b"");
    assert_eq!(output.stderr, b"done\n");
}

/// Whether this platform's process spawn hides a failed exec, asked of `program` with the same
/// standard streams and process group the contained invocation gives a tool.
///
/// glibc's `posix_spawn` learns that the exec failed through memory the child shares with the
/// caller (`CLONE_VM | CLONE_VFORK`). A user-mode emulator, such as an amd64 container on an
/// Apple Silicon host, runs that clone as a plain fork, so the errno never reaches the caller:
/// the spawn succeeds and the child exits with glibc's status 127 having written nothing
/// (issue #55). A native Linux kernel reports the failure from the spawn itself.
fn spawn_hides_a_failed_exec(program: &Path) -> bool {
    let spawned = Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn();
    match spawned {
        Ok(mut child) => {
            let _ = child.wait();
            true
        }
        Err(_) => false,
    }
}

#[test]
fn an_absent_tool_is_a_typed_failure_rather_than_a_panic() {
    let missing = scratch("no-such-tool");
    let _ = fs::remove_file(&missing);
    let path = missing.to_string_lossy().into_owned();

    let outcome = Invocation {
        tool: Tool::Conntrack,
        program: &path,
        arguments: &[],
        deadline: DEADLINE,
    }
    .run("");

    match outcome {
        Err(error) => assert_eq!(
            error,
            Error::Tool {
                tool: Tool::Conntrack,
                status: None
            }
        ),
        // Accepted only where the probe shows the spawn itself cannot see the failed exec; on a
        // native kernel this is still a failure of the case. Every caller treats a status other
        // than zero as `Error::Tool`, so the tool is a typed failure there too.
        Ok(output) => {
            assert!(
                spawn_hides_a_failed_exec(&missing),
                "a native spawn must report the absent tool, not run it: {output:?}"
            );
            assert_eq!(
                output,
                Output {
                    exit_code: Some(127),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                }
            );
        }
    }
}

#[test]
fn only_a_rule_that_accepts_new_connections_from_the_tap_counts_as_a_way_out() {
    let denied = r#"table inet soma_0a0b0c0d {
	chain forward {
		type filter hook forward priority filter; policy drop;
		iifname "tap0" ether saddr != 02:01:02:03:04:05 drop
		iifname "tap0" ip daddr @protected4 drop
		iifname "tap0" tcp dport 25 drop
		iifname "tap0" udp dport 53 drop
		iifname "tap0" tcp dport 53 drop
		iifname "vs0" oifname "tap0" ip daddr 10.200.0.5 ct state established,related accept
	}
}"#;
    assert!(!super::chain_forwards(denied, "tap0"));

    // The tool prints the states in its own order, and either order is a way out.
    for states in ["new,established", "established,new"] {
        let open = format!(
            "{denied}\n\t\tiifname \"tap0\" oifname \"sv0a0b0c0d\" ct state {states} accept\n"
        );
        assert!(super::chain_forwards(&open, "tap0"), "{states}");
    }
    // A published port's inbound rule names `new` but arrives on the veth, so it is not one.
    let published = "\t\tiifname \"vs0\" oifname \"tap0\" ip daddr 10.200.0.5 tcp dport 8080 ct state new,established accept";
    assert!(!super::chain_forwards(published, "tap0"));
    // Established-only on the tap is a reply path, not a way out.
    let reply = "\t\tiifname \"tap0\" ip saddr 10.200.0.5 ct state established,related accept";
    assert!(!super::chain_forwards(reply, "tap0"));
}
