//! Bounded direct command execution: argv `execve` in the environment, directory, and account
//! the command names, its own process group, one bounded poll loop over both pipes with exact
//! accounting, absolute deadline, and a bounded reap of everything the command leaves behind.
//!
//! A command is over when its own process has exited and nothing left in its process group
//! holds its output pipes. Output is read until both pipes close or, when only something outside
//! that group still holds them, for a short drain after the exit; the status reported is the
//! process's own. A group member that keeps a pipe past the deadline makes the command a
//! timeout, as a command that never exited is. That timeout is like every other: it also ends
//! what the command moved out of its group, so `setsid server >log 2>&1 & tail -f log & echo up`
//! loses the correctly detached `server` because `tail` kept a pipe (see [`crate::survivors`]).
//! A group that keeps starting processes is treated as still holding (see [`writers`]).
//!
//! No output is queued and no reader thread exists, so a hostile process that writes without
//! end cannot grow the agent beyond one fixed buffer plus one admitted chunk.

use std::io::Write as _;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use soma_guest::{GuestCommand, TerminalStatus};

use crate::descendants;
use crate::environment::{InvalidInvocation, Invocation};
use crate::held;
use crate::output::{Ending, OutputBudget, terminal_status};
use crate::pid1;
use crate::processes;
use crate::survivors;
use crate::timings::{self, Step};

mod exit;
mod lapse;
mod pipes;
pub(crate) mod rlimit;
mod source;
mod wait;
mod writers;

/// Time the killed process group is given to die while its pipes are drained.
pub const KILL_GRACE: Duration = Duration::from_millis(500);
/// How long the pipes are drained after a command's deadline, before the reap.
///
/// The terminal report must reach the host within [`crate::lifecycle::DELIVERY_GRACE`] of the
/// deadline, or the session is lost with the Instance, and a host built before that grace was
/// raised reads it for one second only. A process the command moved out of its group (`setsid`,
/// `timeout`, a daemon) can keep the command's pipe open after the group is killed, and a drain
/// of the whole [`KILL_GRACE`] would spend half of what such a host allows. So after a deadline
/// the drain is a fraction of it, and no drain of any kind runs later than this long past the
/// deadline.
pub const TIMEOUT_DRAIN: Duration = Duration::from_millis(100);
/// How long the pipes are drained after the command's own process has exited.
///
/// What that process wrote is already in the pipes, and reading it out is not bounded by this:
/// it is delivered in full, up to the output allowance and the command's deadline, however slow
/// the sink. The wait is for whoever else still holds the pipes: a daemon the command started on
/// purpose keeps them open for as long as it lives, and waiting for it turned a command that had
/// exited zero into one that timed out.
///
/// "Whoever else" is a process outside the command's group. One the command left inside its
/// group with a pipe open (`sh -c 'worker & echo started'`) is still the command writing: it is
/// read from for as long as it holds the pipe, and looked for once per this interval. What the
/// pipes hold when the group is first found to hold none is the last of the command's output
/// and is delivered in full under the same two limits. That is everything in the pipes at that
/// moment, so up to one pipe capacity written by a process outside the group goes with it.
pub const EXIT_DRAIN: Duration = Duration::from_millis(100);
/// Longest a command that exited waits for what it left in its group to leave it, before the kill.
///
/// Only a command that left something in its group pays for it, and never past its deadline.
pub const LEAVE_GRACE: Duration = Duration::from_millis(250);
/// Longest the reap that ends a command waits for what it killed to leave the process table.
///
/// Together with [`TIMEOUT_DRAIN`] this is the most a command can cost after its deadline, and
/// it leaves three quarters of that second for the report itself. A killed process that takes
/// longer (a large address space, a thread stuck in the kernel) is left to the next reap.
pub const REAP_BUDGET: Duration = Duration::from_millis(150);
/// Resident bytes one command may cost the agent beyond its fixed stacks and the sink.
///
/// The bounded loop owns one `MAX_CHUNK_BYTES` read buffer and hands the sink one borrowed
/// prefix of that same buffer, so nothing scales with the volume a child produces.
pub const RESIDENT_OUTPUT_BYTES: usize = crate::output::MAX_CHUNK_BYTES;

/// Minimum open-file descriptor limit raised for executed commands so workloads such as
/// `dockerd`, package bundlers, and headless browsers do not hit Linux's default 1024 ceiling.
pub const MIN_NOFILE_LIMIT: libc::rlim_t = 65_536;

/// Destination for admitted output chunks.
///
/// The slice borrows the executor's fixed buffer and is valid only for the call.
pub trait OutputSink {
    /// Delivers one nonempty admitted stdout chunk.
    ///
    /// # Errors
    ///
    /// Returns [`SinkFault`] if the chunk could not be delivered; execution is then aborted.
    fn stdout(&mut self, bytes: &[u8]) -> Result<(), SinkFault>;
    /// Delivers one nonempty admitted stderr chunk.
    ///
    /// # Errors
    ///
    /// Returns [`SinkFault`] if the chunk could not be delivered; execution is then aborted.
    fn stderr(&mut self, bytes: &[u8]) -> Result<(), SinkFault>;
}

/// The sink rejected output and the command must be aborted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SinkFault;

/// Redacted executor failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutorFault {
    /// The command violated a local bound.
    Invocation(InvalidInvocation),
    /// The output sink failed; the process group was killed and reaped.
    Sink,
    /// The child could not be identified as a process group leader.
    ProcessGroup,
}

/// Result of one bounded execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Completion {
    /// The protocol terminal status.
    pub status: TerminalStatus,
    /// The process group that was created, killed, and reaped.
    pub process_group: i32,
    /// Stdout bytes delivered to the sink.
    pub stdout_bytes: u64,
    /// Stderr bytes delivered to the sink.
    pub stderr_bytes: u64,
}

/// Executes one command to completion, streaming admitted output into the sink.
///
/// # Errors
///
/// Returns an executor fault; process results including `execve` failure are ordinary statuses.
pub fn execute(
    command: &GuestCommand,
    sink: &mut impl OutputSink,
) -> Result<Completion, ExecutorFault> {
    let invocation = Invocation::from_command(command).map_err(ExecutorFault::Invocation)?;
    // Read before the spawn, so everything the command starts is at or after it.
    let since = processes::ticks_since_boot();
    let deadline = Instant::now() + Duration::from_millis(u64::from(command.timeout_millis()));
    let mut child = match timings::measure(Step::Spawn, || spawn(&invocation, command.stdin())) {
        Ok(child) => child,
        Err(errno) => {
            return Ok(Completion {
                status: terminal_status(false, false, Ending::ExecFailed(errno)),
                process_group: 0,
                stdout_bytes: 0,
                stderr_bytes: 0,
            });
        }
    };
    let process_group = i32::try_from(child.id()).unwrap_or(0);
    if process_group <= 1 {
        let _ = child.kill();
        let _ = child.wait();
        return Err(ExecutorFault::ProcessGroup);
    }
    // The command's own process is the agent's to collect, so the reaps that run while its
    // output is streamed and its exit is awaited (`pid1::reap_due`) step around it.
    let held = held::hold(process_group);
    let descriptor = exit::open(&child);
    let mut budget = OutputBudget::new(command.output_bytes());
    let streamed = timings::measure(Step::Stream, || {
        pipes::stream(
            (child.stdout.take(), child.stderr.take()),
            &mut budget,
            sink,
            deadline,
            process_group,
            descriptor.as_ref(),
        )
    });
    let waited = timings::measure(Step::Wait, || {
        wait::for_child(
            &mut child,
            descriptor.as_ref(),
            streamed.kill_by,
            process_group,
        )
    });
    // The wait is over, so what is left of the command is collected by whichever reap finds it.
    drop(held);
    // A command that closed its output and then ran past its deadline timed out like any other;
    // the kill that ended it is the agent's own and says nothing about the command.
    let timed_out = streamed.timed_out || waited.overran;
    let abnormal = timed_out || streamed.limit_hit || streamed.sink_failed;
    let clean_exit = !abnormal && waited.ending == Ending::Exited(0);
    timings::measure(Step::Reap, || {
        if !abnormal {
            let leave_by = deadline.min(Instant::now() + LEAVE_GRACE);
            descendants::await_leavers(process_group, leave_by);
        }
        let until = Instant::now() + REAP_BUDGET;
        if clean_exit {
            // A clean exit(0) whose group has already closed stdout and stderr sends SIGHUP:
            // ordinary forgotten background jobs terminate at once, while a daemon detached with
            // `setsid` (left the group) or `nohup` (ignores SIGHUP) survives.
            descendants::hangup_group(process_group);
        } else {
            // A non-zero exit, signal death, timeout, output limit, or sink failure terminates the
            // entire process group unconditionally, and abnormal endings also sweep strays outside
            // the group (see `crate::survivors`).
            descendants::kill_group(process_group);
        }
        if abnormal {
            // Before the wait below, which can spend the whole budget on one large process.
            survivors::sweep_command_strays(survivors::SURVIVORS_FILE, since, until);
        }
        descendants::reap_group(process_group, until);
        pid1::reap_orphans();
    });
    if streamed.sink_failed {
        return Err(ExecutorFault::Sink);
    }
    Ok(Completion {
        status: terminal_status(streamed.limit_hit, timed_out, waited.ending),
        process_group,
        stdout_bytes: streamed.stdout_bytes,
        stderr_bytes: streamed.stderr_bytes,
    })
}

/// Spawns the child and hands it its standard input before any output is read.
///
/// The input is written in one go and the pipe is then closed, so a program that reads to the
/// end sees exactly these bytes and one that reads nothing is not kept waiting. This cannot
/// deadlock against a child that writes without reading: the wire contract bounds the input
/// below the capacity of a Linux pipe, so the write completes into the kernel buffer whether or
/// not anything has read from it yet.
fn spawn(invocation: &Invocation, stdin: &[u8]) -> Result<Child, i32> {
    rlimit::raise_nofile_limit();
    let mut builder = Command::new(invocation.program());
    builder
        .args(invocation.arguments())
        .env_clear()
        .envs(invocation.environment().iter().cloned())
        .current_dir(invocation.working_directory())
        .stdin(if stdin.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(credentials) = invocation.credentials() {
        builder.uid(credentials.uid).gid(credentials.gid);
    }
    // No `pre_exec` hook, on purpose: any hook forces the standard library to `fork()` the agent,
    // while without one a command that names no account is started with `posix_spawn`, which
    // neither copies the agent's page tables nor leaves its pages copy-on-write. The workload
    // still never starts in the agent's realtime band: the agent holds the band with
    // `SCHED_RESET_ON_FORK`, so the kernel starts this child at the default policy (see
    // `crate::priority`).
    let mut child = builder
        .spawn()
        .map_err(|error| error.raw_os_error().unwrap_or(libc::EIO))?;
    if let Some(mut pipe) = child.stdin.take() {
        // A child that exited before reading closes the pipe, which is its own answer rather
        // than an agent fault, so the write's outcome does not change the command's status.
        let _ = pipe.write_all(stdin);
    }
    Ok(child)
}

#[cfg(test)]
mod tests;
