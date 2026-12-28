use std::time::Duration;

use super::process;

pub(super) const COMMAND: &str = "docker";
pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the daemon has to start a command in a container that already runs.
const START_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const CONTROL_OUTPUT_LIMIT: u64 = 1_048_576;

pub(super) fn command(args: &[&str], timeout: Duration) -> process::Result {
    command_owned(
        &args
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>(),
        timeout,
        CONTROL_OUTPUT_LIMIT,
    )
}

pub(super) fn command_owned(
    args: &[String],
    timeout: Duration,
    output_limit: u64,
) -> process::Result {
    process::run(COMMAND, args, timeout, output_limit).unwrap_or_else(|_| process::Result::none())
}

/// [`command`], but one an interrupt of the run ends.
pub(super) fn command_interruptible(args: &[&str], timeout: Duration) -> process::Result {
    let args: Vec<_> = args.iter().map(|value| (*value).to_owned()).collect();
    process::run_interruptible(COMMAND, &args, timeout, CONTROL_OUTPUT_LIMIT)
        .unwrap_or_else(|_| process::Result::none())
}

/// Runs a program that announces its start, allowing it `timeout` from then on.
pub(super) fn command_announced(
    args: &[String],
    timeout: Duration,
    output_limit: u64,
) -> process::Result {
    process::run_announced(COMMAND, args, START_TIMEOUT, timeout, output_limit)
        .unwrap_or_else(|_| process::Result::none())
}
