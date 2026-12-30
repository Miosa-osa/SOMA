use std::{
    io::{self, Read},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{ExecutionStatus, ProcessFailureKind};

use super::{Interrupt, ProcessInvocation, ProcessOutput, ProcessRunner};

const POLL_INTERVAL: Duration = Duration::from_millis(2);

/// How long the readers have to take what a process that had to be stopped left in its pipes.
const DRAIN: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SystemProcessRunner {
    pub(crate) interrupt: Interrupt,
}

impl ProcessRunner for SystemProcessRunner {
    fn run(&self, invocation: &ProcessInvocation) -> Result<ProcessOutput, ProcessFailureKind> {
        let started = Instant::now();
        let mut command = Command::new(invocation.program());
        command
            .args(invocation.arguments())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        if (self.interrupt.watched)() {
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
        }
        let mut child = command.spawn().map_err(|error| map_spawn_error(&error))?;

        let stdout = take_stdout(&mut child)?;
        let stderr = take_stderr(&mut child)?;
        let budget = Arc::new(CaptureBudget::new(invocation.output_limit()));
        let stdout_reader = capture(stdout, Arc::clone(&budget));
        let stderr_reader = capture(stderr, Arc::clone(&budget));

        let observed_status = loop {
            if budget.failed.load(Ordering::Acquire) {
                terminate(&mut child)?;
                break ExecutionStatus::Signaled;
            }
            if budget.exceeded.load(Ordering::Acquire) {
                terminate(&mut child)?;
                break ExecutionStatus::OutputLimitExceeded;
            }
            if invocation.is_interruptible() && (self.interrupt.raised)() {
                terminate(&mut child)?;
                break ExecutionStatus::Signaled;
            }
            if started.elapsed() >= invocation.timeout() {
                terminate(&mut child)?;
                break ExecutionStatus::TimedOut;
            }
            // A process the CLI left behind may hold a pipe open after the CLI has exited, and
            // until it is closed the output is not known to be whole.
            if stdout_reader.is_finished()
                && stderr_reader.is_finished()
                && let Some(exit) = child
                    .try_wait()
                    .map_err(|_| ProcessFailureKind::WaitFailed)?
            {
                break exit.code().map_or(ExecutionStatus::Signaled, |code| {
                    ExecutionStatus::Exited { code }
                });
            }
            thread::sleep(POLL_INTERVAL);
        };

        let drained = Instant::now() + DRAIN;
        let stdout = stdout_reader.take(drained)?;
        let stderr = stderr_reader.take(drained)?;
        if budget.failed.load(Ordering::Acquire) {
            return Err(ProcessFailureKind::ReadFailed);
        }
        let status = if budget.exceeded.load(Ordering::Acquire) {
            ExecutionStatus::OutputLimitExceeded
        } else {
            observed_status
        };

        Ok(ProcessOutput::with_observed_bytes(
            status,
            stdout.bytes,
            stdout.observed_bytes,
            stderr.bytes,
            stderr.observed_bytes,
            elapsed_millis(started.elapsed()),
        ))
    }
}

struct CaptureBudget {
    remaining: AtomicUsize,
    exceeded: AtomicBool,
    failed: AtomicBool,
}

impl CaptureBudget {
    const fn new(limit: usize) -> Self {
        Self {
            remaining: AtomicUsize::new(limit),
            exceeded: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        }
    }

    fn claim(&self, requested: usize) -> usize {
        let mut current = self.remaining.load(Ordering::Acquire);
        loop {
            let granted = current.min(requested);
            match self.remaining.compare_exchange_weak(
                current,
                current - granted,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return granted,
                Err(observed) => current = observed,
            }
        }
    }
}

/// One stream being read, and what was read of it so far.
///
/// The thread is never joined while it reads: a pipe a stranger holds open would hold the caller
/// for as long. It ends when the pipe closes or the output limit is used up.
struct Capture {
    captured: Arc<Mutex<CapturedStream>>,
    reader: thread::JoinHandle<Result<(), ProcessFailureKind>>,
}

impl Capture {
    fn is_finished(&self) -> bool {
        self.reader.is_finished()
    }

    /// What was read, waiting until `deadline` for the end of the stream.
    fn take(self, deadline: Instant) -> Result<CapturedStream, ProcessFailureKind> {
        while !self.is_finished() && Instant::now() < deadline {
            thread::sleep(POLL_INTERVAL);
        }
        if self.is_finished() {
            self.reader
                .join()
                .map_err(|_| ProcessFailureKind::ReaderPanicked)??;
        }
        let mut captured = self.captured.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(std::mem::take(&mut *captured))
    }
}

fn capture(mut stream: impl Read + Send + 'static, budget: Arc<CaptureBudget>) -> Capture {
    let captured = Arc::new(Mutex::new(CapturedStream::default()));
    let kept = Arc::clone(&captured);
    let reader = thread::spawn(move || {
        let mut chunk = [0_u8; 8_192];
        loop {
            let Ok(read) = stream.read(&mut chunk) else {
                budget.failed.store(true, Ordering::Release);
                return Err(ProcessFailureKind::ReadFailed);
            };
            if read == 0 {
                return Ok(());
            }
            let granted = budget.claim(read);
            {
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                kept.observed_bytes = kept
                    .observed_bytes
                    .saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
                kept.bytes.extend_from_slice(&chunk[..granted]);
            }
            if granted < read {
                budget.exceeded.store(true, Ordering::Release);
                return Ok(());
            }
        }
    });
    Capture { captured, reader }
}

#[derive(Default)]
struct CapturedStream {
    bytes: Vec<u8>,
    observed_bytes: u64,
}

fn terminate(child: &mut std::process::Child) -> Result<(), ProcessFailureKind> {
    if child
        .try_wait()
        .map_err(|_| ProcessFailureKind::WaitFailed)?
        .is_some()
    {
        return Ok(());
    }
    child.kill().map_err(|_| ProcessFailureKind::KillFailed)?;
    child.wait().map_err(|_| ProcessFailureKind::WaitFailed)?;
    Ok(())
}

fn take_stdout(
    child: &mut std::process::Child,
) -> Result<std::process::ChildStdout, ProcessFailureKind> {
    if let Some(stdout) = child.stdout.take() {
        Ok(stdout)
    } else {
        terminate(child)?;
        Err(ProcessFailureKind::PipeUnavailable)
    }
}

fn take_stderr(
    child: &mut std::process::Child,
) -> Result<std::process::ChildStderr, ProcessFailureKind> {
    if let Some(stderr) = child.stderr.take() {
        Ok(stderr)
    } else {
        terminate(child)?;
        Err(ProcessFailureKind::PipeUnavailable)
    }
}

fn map_spawn_error(error: &io::Error) -> ProcessFailureKind {
    match error.kind() {
        io::ErrorKind::NotFound => ProcessFailureKind::ExecutableUnavailable,
        io::ErrorKind::PermissionDenied => ProcessFailureKind::PermissionDenied,
        _ => ProcessFailureKind::SpawnFailed,
    }
}

fn elapsed_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
