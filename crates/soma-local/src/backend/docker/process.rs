use std::{
    io::{ErrorKind, Read, Result as IoResult},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::interrupt;

/// The longest line taken for an announcement.
const ANNOUNCEMENT_LIMIT: usize = 64;

pub(super) struct Result {
    /// The line the program announced its start with, when it was asked for one and wrote it.
    /// It is no part of the output, and neither counts against its limit.
    pub(super) announced: Option<Announced>,
    pub(super) status: Option<ExitStatus>,
    pub(super) stdout: Stream,
    pub(super) stderr: Stream,
    pub(super) timed_out: bool,
    pub(super) output_limited: bool,
}

/// The first line of a program's output, and when it arrived.
pub(super) struct Announced {
    pub(super) line: String,
    at: Instant,
}

impl Result {
    /// What is known of a program that could not be run or watched.
    pub(super) fn none() -> Self {
        Self {
            announced: None,
            status: None,
            stdout: Stream::default(),
            stderr: Stream::default(),
            timed_out: false,
            output_limited: false,
        }
    }

    pub(super) fn succeeded(&self) -> bool {
        !self.timed_out
            && !self.output_limited
            && self.status.is_some_and(|status| status.success())
    }
}

/// One output stream: the bytes kept, and how many the program was seen to write.
#[derive(Default)]
pub(super) struct Stream {
    pub(super) bytes: Vec<u8>,
    pub(super) observed: u64,
}

/// The bytes both streams of one program may still keep between them.
struct Allowance {
    remaining: AtomicU64,
    exceeded: AtomicBool,
}

impl Allowance {
    /// Takes up to `wanted` bytes, and notes when there were fewer left than that.
    fn take(&self, wanted: usize) -> usize {
        let wanted = wanted as u64;
        let before = self
            .remaining
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                Some(left.saturating_sub(wanted))
            })
            .unwrap_or_default();
        if before < wanted {
            self.exceeded.store(true, Ordering::Release);
        }
        usize::try_from(before.min(wanted)).unwrap_or_default()
    }
}

/// Runs `program` until it exits, `timeout` passes, or its two streams together exceed
/// `output_limit` bytes; either of the last two kills it.
pub(super) fn run(
    program: &str,
    args: &[String],
    timeout: Duration,
    output_limit: u64,
) -> std::io::Result<Result> {
    watch(program, args, None, timeout, output_limit, false)
}

/// [`run`], but an interrupt of the run it belongs to kills the program as well.
pub(super) fn run_interruptible(
    program: &str,
    args: &[String],
    timeout: Duration,
    output_limit: u64,
) -> std::io::Result<Result> {
    watch(program, args, None, timeout, output_limit, true)
}

/// Runs a program that writes one line to its standard output as it starts.
///
/// `timeout` counts from that line, and a program that has not written it within `startup` has
/// timed out without starting. An interrupt of the run it belongs to kills it.
pub(super) fn run_announced(
    program: &str,
    args: &[String],
    startup: Duration,
    timeout: Duration,
    output_limit: u64,
) -> std::io::Result<Result> {
    watch(program, args, Some(startup), timeout, output_limit, true)
}

fn watch(
    program: &str,
    args: &[String],
    startup: Option<Duration>,
    timeout: Duration,
    output_limit: u64,
    interruptible: bool,
) -> std::io::Result<Result> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    if interrupt::watched() {
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
    }
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");
    let allowance = Arc::new(Allowance {
        remaining: AtomicU64::new(output_limit),
        exceeded: AtomicBool::new(false),
    });
    let kept = Arc::clone(&allowance);
    let announced = Arc::new(OnceLock::new());
    let heard = Arc::clone(&announced);
    let stdout_reader = thread::spawn(move || {
        let mut stdout = stdout;
        if startup.is_some()
            && let Some(line) = read_line(&mut stdout)?
        {
            let at = Instant::now();
            heard.set(Announced { line, at }).ok();
        }
        read_within(stdout, &kept)
    });
    let kept = Arc::clone(&allowance);
    let stderr_reader = thread::spawn(move || read_within(stderr, &kept));
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        timed_out = match (startup, announced.get()) {
            (Some(startup), None) => started.elapsed() >= startup,
            (Some(_), Some(Announced { at, .. })) => at.elapsed() >= timeout,
            (None, _) => started.elapsed() >= timeout,
        };
        if timed_out
            || allowance.exceeded.load(Ordering::Acquire)
            || (interruptible && interrupt::raised())
        {
            child.kill().ok();
            break Some(child.wait()?);
        }
        thread::sleep(Duration::from_millis(2));
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| std::io::Error::other("stdout reader panicked"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| std::io::Error::other("stderr reader panicked"))??;
    Ok(Result {
        announced: Arc::into_inner(announced).and_then(OnceLock::into_inner),
        status,
        stdout,
        stderr,
        timed_out,
        output_limited: allowance.exceeded.load(Ordering::Acquire),
    })
}

/// Reads one short line, a byte at a time so that nothing after it is consumed.
fn read_line<R: Read>(reader: &mut R) -> IoResult<Option<String>> {
    let mut line = Vec::new();
    let mut byte = [0_u8];
    while line.len() < ANNOUNCEMENT_LIMIT {
        match reader.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) if byte[0] == b'\n' => return Ok(String::from_utf8(line).ok()),
            Ok(_) => line.push(byte[0]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// Reads to the end, keeping what the allowance has room for and counting the rest.
fn read_within<R: Read>(mut reader: R, allowance: &Allowance) -> IoResult<Stream> {
    let mut stream = Stream::default();
    let mut chunk = [0_u8; 8_192];
    loop {
        let read = match reader.read(&mut chunk) {
            Ok(0) => return Ok(stream),
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        stream.observed = stream.observed.saturating_add(read as u64);
        let kept = allowance.take(read);
        stream.bytes.extend_from_slice(&chunk[..kept]);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_output_limit_is_shared_by_both_streams() {
        let script = "printf 123456; printf 123456 >&2".to_owned();
        let result = run(
            "/bin/sh",
            &["-c".to_owned(), script],
            Duration::from_secs(10),
            10,
        )
        .expect("the shell runs");

        assert!(result.output_limited);
        assert_eq!(result.stdout.bytes.len() + result.stderr.bytes.len(), 10);
    }

    #[test]
    fn an_announcement_starts_the_clock_and_is_no_part_of_the_output() {
        let run_script = |script: &str, timeout| {
            run_announced(
                "/bin/sh",
                &["-c".to_owned(), script.to_owned()],
                Duration::from_secs(10),
                timeout,
                3,
            )
            .expect("the shell runs")
        };

        let result = run_script(
            "sleep 0.3; echo started; printf abc",
            Duration::from_millis(200),
        );
        assert_eq!(
            result.announced.map(|heard| heard.line).as_deref(),
            Some("started")
        );
        assert_eq!(result.stdout.bytes, b"abc");
        assert!(!result.timed_out && !result.output_limited);

        let result = run_script("echo started; exec sleep 30", Duration::from_millis(50));
        assert!(result.timed_out && result.announced.is_some());
    }
}
