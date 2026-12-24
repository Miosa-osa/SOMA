//! What a command leaves running in its own process group after its own process has exited.

use std::time::{Duration, Instant};

use soma_guest::TerminalStatus;

use super::{command, group_is_gone, run};

#[test]
fn output_written_in_the_group_after_the_command_exited_is_delivered() {
    // The shell exits at once and the writer it left in its group speaks half a second later,
    // well past the drain that follows an exit. The command used to end 100 ms after the shell
    // did, with a zero status and the writer's line lost.
    let (completion, sink) = run(&command(
        "/bin/sh",
        &["-c", "(/bin/sleep 0.5; echo late) & echo started"],
        10_000,
        64,
    ));

    assert_eq!(completion.status, TerminalStatus::Exited(0));
    assert_eq!(sink.stdout, b"started\nlate\n");
    assert!(group_is_gone(completion.process_group));
}

#[test]
fn a_group_member_that_gave_the_pipes_up_is_not_waited_for() {
    // It can write nothing more to the command's output, so only the exit drain is spent on it.
    let started = Instant::now();
    let (completion, sink) = run(&command(
        "/bin/sh",
        &["-c", "/bin/sleep 20 >/dev/null 2>&1 & echo started"],
        10_000,
        64,
    ));

    assert_eq!(completion.status, TerminalStatus::Exited(0));
    assert_eq!(sink.stdout, b"started\n");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "a member without the pipes was waited for: {:?}",
        started.elapsed()
    );
    assert!(group_is_gone(completion.process_group));
}

#[test]
fn a_group_member_that_holds_the_pipes_past_the_deadline_makes_the_command_a_timeout() {
    // Reporting the shell's zero here would say the output is complete when it was cut off.
    let started = Instant::now();
    let (completion, sink) = run(&command(
        "/bin/sh",
        &["-c", "/bin/sleep 20 & echo started"],
        700,
        64,
    ));

    assert_eq!(completion.status, TerminalStatus::TimedOut);
    assert_eq!(sink.stdout, b"started\n");
    assert!(started.elapsed() >= Duration::from_millis(700));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(group_is_gone(completion.process_group));
}

#[test]
fn a_process_that_left_the_group_and_gave_the_pipes_up_outlives_a_command_that_ends_at_once() {
    // The shape `scripts/persistence-gate.sh` starts its background process with: the command
    // must end with the shell's status, without its timeout, and leave the process running.
    let started = Instant::now();
    let (completion, sink) = run(&command(
        "/bin/sh",
        &["-c", "setsid /bin/sleep 20 >/dev/null 2>&1 & echo $!"],
        10_000,
        64,
    ));
    let pid: i32 = String::from_utf8_lossy(&sink.stdout)
        .trim()
        .parse()
        .expect("the background process id");
    // SAFETY: signal zero performs only a permission and existence check.
    let running = unsafe { libc::kill(pid, 0) } == 0;
    // SAFETY: `kill` on the sleeper this test started has no memory preconditions.
    unsafe { libc::kill(pid, libc::SIGKILL) };

    assert_eq!(completion.status, TerminalStatus::Exited(0));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(running, "the detached process was ended with the command");
}
