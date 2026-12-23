//! What a close does to the jobs a shell started, which outlive the shell's own process group.

use std::time::{Duration, Instant};

use soma_guest::{PtyOutcome, PtyRequest};

use super::super::Terminal;
use super::{PATIENCE, opened, read_until, type_line};

/// A job the shell put in its own process group is still part of the terminal a close ends.
#[test]
fn closing_ends_the_jobs_the_shell_started_in_their_own_process_groups() {
    let mut terminal = opened(80, 24);
    // An interactive shell runs with job control, so the background job leads its own group
    // and a signal to the shell's group never reaches it.
    let job = start_job(&mut terminal, "");

    assert_eq!(terminal.perform(&PtyRequest::Close), PtyOutcome::Closed);

    assert!(ends(job), "the background job outlived the close");
}

/// A shell that left before its job is still the session a close ends, whatever init reaped
/// in between.
#[test]
fn closing_ends_the_jobs_of_a_shell_that_exited_before_them() {
    let mut terminal = opened(80, 24);
    // The job keeps the terminal open, so the stream never reports its end and the session
    // stays in the slot with a shell that has exited.
    let job = start_job(&mut terminal, "; exit");
    let shell = row(job).expect("the job's row").session;
    let deadline = Instant::now() + PATIENCE;
    while !row(shell).is_some_and(|row| row.zombie) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(row(shell).is_some_and(|row| row.zombie), "the shell exited");

    // What init does at the end of every command, narrowed to this one child so that no
    // other test's is taken. A shell collected here gave its number away, and the close that
    // followed found no session to end and left the job running.
    let reaped = crate::held::reap_listed(&[row(shell).expect("the shell's row")]);
    assert_eq!(reaped, 0, "init collected a shell its session still held");

    assert_eq!(terminal.perform(&PtyRequest::Close), PtyOutcome::Closed);

    assert!(
        ends(job),
        "the job of a shell that had exited outlived the close"
    );
    assert!(row(shell).is_none(), "the close collected the shell");
}

/// Starts a background job at the terminal, followed by `then`, and returns the job's number.
fn start_job(terminal: &mut Terminal, then: &str) -> i32 {
    // The quotes keep the typed line, which the terminal echoes, from matching the answer.
    let line = format!("/bin/sleep 300 & echo job-is-$!-st\"\"arted{then}");
    type_line(terminal, &line);
    let seen = read_until(terminal, "-started");
    seen.rsplit("job-is-")
        .next()
        .and_then(|rest| rest.split('-').next()?.parse().ok())
        .expect("the job's process identifier")
}

/// The process table's row for `pid`, while the process is running or waits to be reaped.
fn row(pid: i32) -> Option<crate::processes::Process> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    crate::processes::parse(pid, &stat)
}

/// Whether the process stops running within the patience.
fn ends(pid: i32) -> bool {
    let running = || row(pid).is_some_and(|row| !row.zombie);
    let deadline = Instant::now() + PATIENCE;
    while running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    !running()
}
