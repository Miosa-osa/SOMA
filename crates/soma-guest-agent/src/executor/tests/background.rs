//! What a command leaves running in its own process group after its own process has exited.

use std::time::{Duration, Instant};

use soma_guest::TerminalStatus;

use super::{SlowCountingSink, command, group_is_gone, run};
use crate::executor::{EXIT_DRAIN, execute};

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
fn output_a_group_member_left_in_the_pipe_before_it_went_is_delivered_to_a_slow_sink() {
    // The shell exits at once with nothing left in the pipe. A writer it left in its group
    // fills most of the pipe 300 ms later and is gone within a millisecond, while the sink
    // takes about half a second to accept that much. The check that follows finds nobody
    // holding the pipe; when that alone ended the command, it reported a zero exit with all
    // but the first few chunks of the writer's output missing.
    const WRITTEN: u64 = 60_000 + 8;
    let mut sink = SlowCountingSink::new(Duration::from_millis(30));
    let started = Instant::now();
    let completion = execute(
        &command(
            "/bin/sh",
            &[
                "-c",
                "(/bin/sleep 0.3; /usr/bin/head -c 60000 /dev/zero) & echo started",
            ],
            10_000,
            1 << 20,
        ),
        &mut sink,
    )
    .expect("executor");
    let elapsed = started.elapsed();

    assert_eq!(completion.status, TerminalStatus::Exited(0));
    assert_eq!((sink.stdout, completion.stdout_bytes), (WRITTEN, WRITTEN));
    assert!(
        elapsed > Duration::from_millis(300) + EXIT_DRAIN * 2,
        "the delivery must outlast the holder check for this to prove anything: {elapsed:?}"
    );
    assert!(group_is_gone(completion.process_group));
}

#[test]
fn output_left_in_the_pipe_at_the_deadline_makes_the_command_a_timeout() {
    // The same writer, with a deadline the sink cannot meet: the output is incomplete, and a
    // zero exit would say it is not.
    let mut sink = SlowCountingSink::new(Duration::from_millis(60));
    let started = Instant::now();
    let completion = execute(
        &command(
            "/bin/sh",
            &[
                "-c",
                "(/bin/sleep 0.2; /usr/bin/head -c 60000 /dev/zero) & echo started",
            ],
            600,
            1 << 20,
        ),
        &mut sink,
    )
    .expect("executor");

    assert_eq!(completion.status, TerminalStatus::TimedOut);
    assert!(sink.stdout < 60_008);
    assert!(started.elapsed() < Duration::from_secs(5));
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

#[test]
fn a_process_still_on_its_way_out_of_the_group_is_not_ended_with_the_command() {
    // The command is over before `setsid` has run, as it is on any guest with a free processor.
    let (completion, sink) = run(&command(
        "/bin/sh",
        &[
            "-c",
            "(/bin/sleep 0.03; exec setsid /bin/sleep 20) >/dev/null 2>&1 & echo $!",
        ],
        10_000,
        64,
    ));
    let pid: i32 = String::from_utf8_lossy(&sink.stdout)
        .trim()
        .parse()
        .expect("the background process id");
    // SAFETY: `getsid` has no memory preconditions.
    let session = unsafe { libc::getsid(pid) };
    // SAFETY: `kill` on the sleeper this test started has no memory preconditions.
    unsafe { libc::kill(pid, libc::SIGKILL) };

    assert_eq!(completion.status, TerminalStatus::Exited(0));
    assert_eq!(
        session, pid,
        "the process was killed before it left the group"
    );
}

#[test]
fn a_nohup_process_that_gave_the_pipes_up_outlives_a_clean_exit() {
    let started = Instant::now();
    let (completion, sink) = run(&command(
        "/bin/sh",
        &["-c", "nohup /bin/sleep 20 >/dev/null 2>&1 & echo $!"],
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
    assert!(running, "the nohup process was ended with the command");
}

#[test]
fn a_nohup_process_is_killed_when_the_command_exits_nonzero() {
    let (completion, _) = run(&command(
        "/bin/sh",
        &["-c", "nohup /bin/sleep 20 >/dev/null 2>&1 & exit 1"],
        10_000,
        64,
    ));

    assert_eq!(completion.status, TerminalStatus::Exited(1));
    assert!(group_is_gone(completion.process_group));
}
