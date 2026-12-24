//! How one exec command line reaches the guest: always through the guest's own `/bin/sh`.
//!
//! Contract C2 carries a command as one string, and what a string means is the shell's to say. A
//! line that looked like plain words used to run as its own argv, and reading it here kept
//! getting it wrong: a newline was taken for a space, so two commands ran as one. Even a line
//! read correctly ran differently, because a shell exports `PWD`, runs a script that has no `#!`
//! line, and words its own refusal of a missing program. No line is provably the same without a
//! shell, so none is run without one.
//!
//! A line over 4096 bytes sent without standard input travels on standard input instead of as an
//! argument, and the same shell evaluates it ([`LONG_LINE_READER`]).
//!
//! The one choice left is whether the shell is a login shell, which reads the profile files on
//! every command.

/// The shell every command line is run by.
pub(super) const SHELL: &str = "/bin/sh";

/// The flag that hands [`SHELL`] a command line: without the profile files, or as a login shell
/// for a host whose configuration sets `shell_free_exec` to `false`.
pub(super) const fn flag(shell_free_exec: bool) -> &'static str {
    if shell_free_exec { "-c" } else { "-lc" }
}

/// Runs a line that arrives on standard input, as [`SHELL`] runs one given as its argument.
///
/// A guest agent below API level 3 takes no argument over 4096 bytes
/// (`soma_guest::LEVEL_TWO_ARGUMENT_BYTES`), so a longer line is sent this way. The same shell
/// evaluates it, with the profile it read, its `$0` and the null device for standard input, and
/// nothing is written to the guest's disk. What still differs is that the shell names `eval` in
/// some of its own messages, and that the guest needs a `cat`: the shell looks in its standard
/// directories first, so the caller's `PATH` need not hold one, and exits 126 when there is none.
/// The `.` keeps the newlines the line ends with, which a command substitution would drop.
pub(super) const LONG_LINE_READER: &str = "__soma_line=$({ command -p cat 2>/dev/null || cat; } && echo .) || exit 126; exec </dev/null; eval \"unset __soma_line; ${__soma_line%.}\"";

/// Whether `text` is sent on standard input, for [`LONG_LINE_READER`] to run.
///
/// Only applies when the command exceeds the Level 2 argument ceiling (`4096` bytes), fits in
/// `stdin` (`<= 32 KiB`), has no NUL byte, and the caller did not already supply `stdin`.
pub(super) fn should_wrap_via_stdin(text: &str, context: &soma::CommandContext) -> bool {
    text.len() > soma_guest::LEVEL_TWO_ARGUMENT_BYTES
        && text.len() <= soma::MAX_STDIN_BYTES
        && context.stdin().is_empty()
        && !text.contains('\0')
}

/// Builds a copy of `context` carrying `script` on standard input, preserving env, cwd, and user.
pub(super) fn context_with_script_stdin(
    context: &soma::CommandContext,
    script: &str,
) -> Option<soma::CommandContext> {
    soma::CommandContext::new(
        context.environment().to_vec(),
        context.working_directory().map(ToOwned::to_owned),
        context.user().map(ToOwned::to_owned),
        script.as_bytes().to_vec(),
    )
    .ok()
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;
