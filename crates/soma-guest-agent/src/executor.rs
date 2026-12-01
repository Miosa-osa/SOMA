//! Bounded direct command execution: argv `execve` in the environment, directory, and account
//! the command names, its own process group, one bounded poll loop over both pipes with exact
//! accounting, absolute deadline, and complete descendant reaping.
//!
//! No output is queued and no reader thread exists, so a hostile process that writes without
//! end cannot grow the agent beyond one fixed buffer plus one admitted chunk.

use std::io::Write as _;
use std::iter;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Once;
use std::thread;
use std::time::{Duration, Instant};

use soma_guest::{GuestCommand, TerminalStatus};

use crate::descendants;
use crate::environment::{InvalidInvocation, Invocation};
use crate::output::{Ending, OutputBudget, terminal_status};
use crate::pid1;
use crate::survivors;
use crate::timings::{self, Step};

mod exit;
mod pipes;

/// Time the killed process group is given to die while its pipes are drained.
pub const KILL_GRACE: Duration = Duration::from_millis(500);
/// How long the pipes are drained after a command's deadline, before the reap.
///
/// The terminal report must reach the host within [`crate::lifecycle::DELIVERY_GRACE`] of the
/// deadline, or the session is lost with the Instance. A process the command moved out of its
/// group (`setsid`, `timeout`, a daemon) can keep the command's pipe open after the group is
/// killed; the reap's sweep ends it, but a drain of the whole [`KILL_GRACE`] first would spend
/// the delivery allowance. So after a deadline the drain is a fraction of it.
pub const TIMEOUT_DRAIN: Duration = Duration::from_millis(100);
/// Resident bytes one command may cost the agent beyond its fixed stacks and the sink.
///
/// The bounded loop owns one `MAX_CHUNK_BYTES` read buffer and hands the sink one borrowed
/// prefix of that same buffer, so nothing scales with the volume a child produces.
pub const RESIDENT_OUTPUT_BYTES: usize = crate::output::MAX_CHUNK_BYTES;

/// First wait between reapability checks after the child's pipes reached their end, on the one
/// path that still polls: a kernel that will not give the agent a process descriptor (see
/// [`exit`]).
///
/// A child that closed its pipes is already inside its own exit and becomes reapable within
/// microseconds, so the first check must not cost more than that; the flat ceiling below would
/// otherwise dominate every short command whenever the parent lost that race.
const FIRST_WAIT_POLL: Duration = Duration::from_micros(50);
/// Minimum open-file descriptor limit raised for executed commands so workloads such as
/// `dockerd`, package bundlers, and headless browsers do not hit Linux's default 1024 ceiling.
pub const MIN_NOFILE_LIMIT: libc::rlim_t = 65_536;

/// Longest wait between reapability checks, for a child that outlives its own pipes.
const WAIT_POLL: Duration = Duration::from_millis(5);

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
    let mut budget = OutputBudget::new(command.output_bytes());
    let streamed = timings::measure(Step::Stream, || {
        pipes::stream(
            child.stdout.take(),
            child.stderr.take(),
            &mut budget,
            sink,
            deadline,
            process_group,
        )
    });
    let ending = timings::measure(Step::Wait, || {
        wait_for_child(&mut child, streamed.kill_by, process_group)
    });
    timings::measure(Step::Reap, || {
        descendants::kill_group(process_group);
        descendants::reap_group(process_group);
        pid1::reap_orphans();
        // On a normal exit (non-timeout, non-output-limit, non-sink-failure), reap only the
        // command's process group so intentionally detached daemons (`setsid`/`nohup`, e.g.
        // `dockerd`, dev servers, headless Chrome) survive exec teardown. Shutdown and
        // pre-capture sweeps still call `descendants::sweep_strays` directly.
        if streamed.timed_out || streamed.limit_hit || streamed.sink_failed {
            survivors::sweep_strays_sparing(survivors::SURVIVORS_FILE);
        }
    });
    if streamed.sink_failed {
        return Err(ExecutorFault::Sink);
    }
    Ok(Completion {
        status: terminal_status(streamed.limit_hit, streamed.timed_out, ending),
        process_group,
        stdout_bytes: streamed.stdout_bytes,
        stderr_bytes: streamed.stderr_bytes,
    })
}

/// Raises `RLIMIT_NOFILE` to at least [`MIN_NOFILE_LIMIT`] once per agent process so spawned
/// commands inherit the higher open-file ceiling without needing a `pre_exec` hook (which would
/// defeat `posix_spawn`).
#[allow(unsafe_code)]
fn raise_nofile_limit() {
    static RAISED: Once = Once::new();
    RAISED.call_once(|| {
        let mut current = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `RLIMIT_NOFILE` is a valid resource and `current` is a valid writable `rlimit`.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut current) } != 0 {
            return;
        }
        let target_max = current.rlim_max.max(MIN_NOFILE_LIMIT);
        let target_cur = current.rlim_cur.max(MIN_NOFILE_LIMIT).min(target_max);
        if target_cur == current.rlim_cur && target_max == current.rlim_max {
            return;
        }
        let raised = libc::rlimit {
            rlim_cur: target_cur,
            rlim_max: target_max,
        };
        // SAFETY: `RLIMIT_NOFILE` is a valid resource and `raised` holds initialized limits.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const raised) } != 0 {
            // Unprivileged test hosts may refuse raising `rlim_max`; fall back to raising
            // `rlim_cur` up to the existing hard ceiling.
            let soft_only = libc::rlimit {
                rlim_cur: current.rlim_cur.max(MIN_NOFILE_LIMIT).min(current.rlim_max),
                rlim_max: current.rlim_max,
            };
            // SAFETY: `RLIMIT_NOFILE` is a valid resource and `soft_only` is within `rlim_max`.
            let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const soft_only) };
        }
    });
}

/// Spawns the child and hands it its standard input before any output is read.
///
/// The input is written in one go and the pipe is then closed, so a program that reads to the
/// end sees exactly these bytes and one that reads nothing is not kept waiting. This cannot
/// deadlock against a child that writes without reading: the wire contract bounds the input
/// below the capacity of a Linux pipe, so the write completes into the kernel buffer whether or
/// not anything has read from it yet.
fn spawn(invocation: &Invocation, stdin: &[u8]) -> Result<Child, i32> {
    raise_nofile_limit();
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

/// The waits between reapability checks, in the order the loop takes them.
///
/// The sequence starts at [`FIRST_WAIT_POLL`], doubles, and saturates at [`WAIT_POLL`]; it is
/// endless, so the loop's absolute deadline is what ends the wait.
fn waits() -> impl Iterator<Item = Duration> {
    iter::successors(Some(FIRST_WAIT_POLL), |poll| {
        Some(poll.saturating_mul(2).min(WAIT_POLL))
    })
}

/// Waits for the child's exit until `until`, then kills its group and collects it.
///
/// A child whose pipes closed has usually exited already, and then one reapability check is all
/// the wait costs. Otherwise the exit is seen on a process descriptor the moment it happens; only
/// a kernel that refuses one sends the wait back to the bounded sleep schedule.
fn wait_for_child(child: &mut Child, until: Instant, process_group: i32) -> Ending {
    match child.try_wait() {
        Ok(Some(status)) => return ending(status),
        Ok(None) => {}
        Err(_) => return Ending::Unknown,
    }
    match exit::watch(child, until) {
        exit::Watched::Exited => child.wait().map_or(Ending::Unknown, ending),
        exit::Watched::Deadline => {
            descendants::kill_group(process_group);
            child.wait().map_or(Ending::Unknown, ending)
        }
        exit::Watched::Unwatchable => poll_for_child(child, until, process_group),
    }
}

fn poll_for_child(child: &mut Child, until: Instant, process_group: i32) -> Ending {
    let mut waits = waits();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return ending(status),
            Ok(None) if Instant::now() < until => {
                thread::sleep(waits.next().unwrap_or(WAIT_POLL));
            }
            Ok(None) => {
                descendants::kill_group(process_group);
                return child.wait().map_or(Ending::Unknown, ending);
            }
            Err(_) => return Ending::Unknown,
        }
    }
}

fn ending(status: ExitStatus) -> Ending {
    if let Some(code) = status.code() {
        return Ending::Exited(code);
    }
    status
        .signal()
        .and_then(|signal| u8::try_from(signal).ok())
        .map_or(Ending::Unknown, Ending::Signaled)
}

#[cfg(test)]
mod tests;
