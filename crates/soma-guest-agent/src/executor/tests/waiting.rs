//! The wait after a child's pipes closed: woken by the exit, and still bounded by the deadline.

use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use soma_guest::TerminalStatus;

use super::{SlowCountingSink, command, group_is_gone, run};
use crate::executor::exit::{self, Watched};
use crate::executor::wait::poll_for_child;
use crate::executor::{EXIT_DRAIN, execute};
use crate::output::Ending;

/// A child in its own process group with nothing attached to its standard streams.
fn leader(program: &str, arguments: &[&str]) -> (Child, i32) {
    let child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("a test child");
    let group = i32::try_from(child.id()).expect("a process identifier");
    (child, group)
}

#[test]
fn the_watch_reports_an_exit_and_the_child_is_then_reaped_with_its_status() {
    let (mut child, _) = leader("/bin/sh", &["-c", "exit 7"]);

    let descriptor = exit::open(&child);
    assert_eq!(
        exit::watch(descriptor.as_ref(), Instant::now() + Duration::from_secs(5)),
        Watched::Exited
    );
    // Readable means exited, so collecting the status cannot block.
    let status = child.try_wait().expect("a wait").expect("an exited child");
    assert_eq!(status.code(), Some(7));
}

#[test]
fn the_watch_gives_up_at_the_deadline_and_leaves_the_kill_to_the_caller() {
    let (mut child, group) = leader("/bin/sleep", &["30"]);
    let started = Instant::now();

    let descriptor = exit::open(&child);
    assert_eq!(
        exit::watch(descriptor.as_ref(), started + Duration::from_millis(200)),
        Watched::Deadline
    );
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        child.try_wait().expect("a wait").is_none(),
        "the watch only waits; it neither signals nor reaps"
    );
    crate::descendants::kill_group(group);
    let _ = child.wait();
}

#[test]
fn a_child_that_outlives_its_pipes_is_killed_at_the_deadline_and_reported_as_timed_out() {
    let started = Instant::now();
    let (completion, _) = run(&command(
        "/bin/sh",
        &["-c", "exec >/dev/null 2>&1; exec /bin/sleep 30"],
        1_500,
        1,
    ));

    // The shell closes the pipes within milliseconds, far inside the deadline, so the deadline
    // lands in the wait. The kill that follows is the agent's own, and a caller told
    // "killed by signal 9" could not tell it from the kernel running out of memory.
    assert_eq!(completion.status, TerminalStatus::TimedOut);
    assert!(started.elapsed() >= Duration::from_millis(1_500));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(group_is_gone(completion.process_group));
}

#[test]
fn a_command_is_over_when_it_exits_even_if_a_daemon_it_started_holds_its_output() {
    // `setsid` moves the sleeper out of the command's group and it inherits stdout, the way a
    // daemon that redirects nothing does. The command used to wait on that pipe until its own
    // deadline and then report a timeout for a shell that had exited zero at once.
    let started = Instant::now();
    let (completion, sink) = run(&command(
        "/bin/sh",
        &["-c", "(setsid /bin/sleep 4 &); echo started"],
        3_000,
        64,
    ));

    assert_eq!(completion.status, TerminalStatus::Exited(0));
    assert_eq!(sink.stdout, b"started\n");
    assert!(
        started.elapsed() < Duration::from_millis(1_500),
        "the exit ended the command, not the deadline: {:?}",
        started.elapsed()
    );
}

#[test]
fn output_the_command_left_in_its_pipe_is_delivered_in_full_past_the_exit_drain() {
    // The shell fills most of a pipe and exits at once, while a daemon it started holds the
    // same pipe. The sink takes far longer than `EXIT_DRAIN` to accept what was already
    // written, the way a stalled host consumer does. The drain bound is for waiting on the
    // daemon; when it also bounded this delivery, the command reported a zero exit with the
    // tail of its output missing.
    const WRITTEN: u64 = 60_000;
    let mut sink = SlowCountingSink::new(Duration::from_millis(30));
    let started = Instant::now();
    let completion = execute(
        &command(
            "/bin/sh",
            &[
                "-c",
                "(setsid /bin/sleep 6 &); /usr/bin/head -c 60000 /dev/zero",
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
        elapsed > EXIT_DRAIN * 2,
        "the delivery must outlast the drain bound for this to prove anything: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "the daemon holding the pipe must not be waited for: {elapsed:?}"
    );
}

#[test]
fn the_sleep_schedule_still_bounds_a_wait_the_kernel_will_not_watch() {
    let (mut exiting, group) = leader("/bin/true", &[]);
    let waited = poll_for_child(&mut exiting, Instant::now() + Duration::from_secs(5), group);
    assert_eq!((waited.ending, waited.overran), (Ending::Exited(0), false));

    let (mut running, group) = leader("/bin/sleep", &["30"]);
    let started = Instant::now();
    let waited = poll_for_child(&mut running, started + Duration::from_millis(200), group);
    assert!(
        waited.overran,
        "a child still running at the bound ran over"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    let _ = running.wait();
}

/// Records, when the command's first output arrives, whether the process that wrote it is held.
#[derive(Default)]
struct HeldProbe {
    seen: Option<(i32, bool)>,
}

impl crate::executor::OutputSink for HeldProbe {
    fn stdout(&mut self, bytes: &[u8]) -> Result<(), crate::executor::SinkFault> {
        let pid = std::str::from_utf8(bytes)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok());
        if let (None, Some(pid)) = (self.seen, pid) {
            self.seen = Some((pid, crate::held::holds(pid)));
        }
        Ok(())
    }

    fn stderr(&mut self, _bytes: &[u8]) -> Result<(), crate::executor::SinkFault> {
        Ok(())
    }
}

/// The init-wide reap now also runs while a command is running, so the command's own process
/// has to be held for that long or the reap would take its exit status (SOMA#214).
#[test]
fn a_running_command_is_held_out_of_the_orphan_reap_until_its_exit_is_collected() {
    let mut probe = HeldProbe::default();
    let completion = execute(
        &command("/bin/sh", &["-c", "echo $$; sleep 0.2; exit 5"], 5_000, 64),
        &mut probe,
    )
    .expect("executor");

    let (pid, held_while_running) = probe.seen.expect("the command printed its process id");
    assert_eq!(pid, completion.process_group);
    assert!(held_while_running, "the running command was not held");
    assert!(!crate::held::holds(pid), "the hold outlived the command");
    assert_eq!(completion.status, TerminalStatus::Exited(5));
}
