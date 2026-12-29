use std::io::{self, Write};

use serde::Serialize;

use crate::{
    cli::OutputFormat,
    model::{
        CapabilityState, CommandReport, DoctorStatus, ENVELOPE_SCHEMA, FailureBody, FileReport,
        MAX_OUTPUT_BYTES_USIZE, PtyReport, Response, ResultBody,
    },
};

const JSON_FIXED_OVERHEAD: usize = 384 * 1_024;
pub const MAX_JSON_BYTES: usize =
    base64_encoded_length(MAX_OUTPUT_BYTES_USIZE) + JSON_FIXED_OVERHEAD;

#[derive(Serialize)]
struct JsonEnvelope<'a> {
    schema: &'static str,
    command: &'static str,
    status: &'static str,
    result: Option<&'a ResultBody>,
    error: Option<&'a FailureBody>,
    receipt: Option<&'a soma::ExecutionReceipt>,
}

pub fn render(
    response: &Response,
    format: OutputFormat,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> io::Result<()> {
    match format {
        OutputFormat::Human => render_human(response, stdout, stderr),
        OutputFormat::Json => render_json(response, stdout),
    }
}

fn render_json(response: &Response, stdout: &mut impl Write) -> io::Result<()> {
    if !response.output_is_within_declared_bound() {
        return Err(io::Error::other(
            "guest output exceeded its declared bound before encoding",
        ));
    }
    let envelope = JsonEnvelope {
        schema: ENVELOPE_SCHEMA,
        command: response.command(),
        status: response.status(),
        result: response.result(),
        error: response.error(),
        receipt: response.receipt(),
    };
    let mut bytes = serde_json::to_vec(&envelope).map_err(io::Error::other)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_JSON_BYTES {
        return Err(io::Error::other("JSON response exceeded its proven bound"));
    }
    stdout.write_all(&bytes)
}

fn render_human(
    response: &Response,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> io::Result<()> {
    match response.result() {
        Some(ResultBody::Command(report)) => {
            stdout.write_all(report.stdout.as_bytes())?;
            stderr.write_all(report.stderr.as_bytes())?;
            render_left_behind(response, report, stderr)
        }
        Some(ResultBody::Version(report)) => {
            writeln!(stdout, "soma {}", report.version)?;
            writeln!(stdout, "commit: {}", report.commit)?;
            writeln!(stdout, "source: {}", report.source)?;
            writeln!(stdout, "contract: {}", report.envelope_schema)?;
            writeln!(
                stdout,
                "macos-development-lifecycle: {}",
                capability(report.macos_development_lifecycle)
            )?;
            writeln!(
                stdout,
                "native-kvm-lifecycle: {}",
                capability(report.native_kvm_lifecycle)
            )?;
            writeln!(stdout, "production-ready: no")
        }
        Some(ResultBody::Doctor(report)) => {
            writeln!(stdout, "doctor: {}", doctor_status(report.status))?;
            writeln!(stdout, "backend: {}", report.backend)?;
            writeln!(stdout, "reason: {}", report.reason)?;
            writeln!(stdout, "runtime-ready: {}", yes_no(report.runtime_ready))?;
            writeln!(stdout, "production-ready: no")
        }
        Some(ResultBody::Machine(report)) => {
            writeln!(stdout, "{}", report.instance_id.as_str())?;
            writeln!(stdout, "state: {}", report.state)
        }
        Some(ResultBody::Inspection(report)) => {
            writeln!(stdout, "{}", report.instance_id.as_str())?;
            writeln!(stdout, "state: {:?}", report.state)?;
            writeln!(stdout, "backend: {:?}", report.backend)
        }
        Some(ResultBody::File(report)) => render_file(response, report, stdout, stderr),
        Some(ResultBody::Pty(report)) => render_pty(response, report, stdout, stderr),
        Some(ResultBody::Resize(report)) => render_resize(report, stdout),
        Some(ResultBody::List(report)) => {
            for entry in &report.sandboxes {
                writeln!(
                    stdout,
                    "{}\tstate: {}\thost: {}",
                    entry.instance_id.as_str(),
                    entry.state,
                    entry.host
                )?;
            }
            for record in &report.unreadable {
                writeln!(
                    stderr,
                    "soma: the record of sandbox {} cannot be read: {}",
                    record.instance_id.as_str(),
                    record.reason
                )?;
            }
            Ok(())
        }
        None => render_failure(response, stderr),
    }
}

/// Prints one filesystem answer.
///
/// A read writes the file's bytes to standard output and nothing else, so redirecting the command
/// to a file reproduces the guest's file exactly. Every other operation prints lines, because
/// none of them has bytes that are the answer.
fn render_file(
    response: &Response,
    report: &FileReport,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> io::Result<()> {
    if report.refused() {
        return render_failure(response, stderr);
    }
    if let Some(content) = &report.content {
        return stdout.write_all(content.as_bytes());
    }
    if let Some(bytes) = report.byte_length {
        return writeln!(stdout, "wrote: {bytes} bytes");
    }
    if let Some(entries) = &report.entries {
        for entry in entries {
            stdout.write_all(entry.name.as_bytes())?;
            writeln!(stdout, "\t{}", entry.kind)?;
        }
        if report.more_entries == Some(true) {
            writeln!(
                stderr,
                "soma: more entries remain than this listing carries"
            )?;
        }
        return Ok(());
    }
    if let Some(exists) = report.exists {
        return writeln!(
            stdout,
            "{}",
            report
                .kind
                .unwrap_or(if exists { "present" } else { "absent" })
        );
    }
    writeln!(stdout, "done")
}

/// Prints one terminal answer.
///
/// A read writes the terminal's bytes to standard output and nothing else, so a pipe carries what
/// the terminal produced byte for byte, escape sequences included. Every other operation prints a
/// line, because none of them has bytes that are the answer.
fn render_pty(
    response: &Response,
    report: &PtyReport,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> io::Result<()> {
    if report.refused() {
        return render_failure(response, stderr);
    }
    if let Some(output) = &report.output {
        stdout.write_all(output.as_bytes())?;
        if report.ended == Some(true) {
            writeln!(stderr, "soma: the terminal session has ended")?;
        }
        return Ok(());
    }
    if let Some(written) = report.written {
        return writeln!(stdout, "typed: {written} bytes");
    }
    if let (Some(columns), Some(rows)) = (report.columns, report.rows) {
        return writeln!(stdout, "{columns}x{rows}");
    }
    writeln!(stdout, "closed")
}

/// Says after a command's own output that its sandbox may still be there, and which one.
///
/// Every other outcome of a command leaves standard error exactly as the guest wrote it, and the
/// exit code tells it.
fn render_left_behind(
    response: &Response,
    report: &CommandReport,
    stderr: &mut impl Write,
) -> io::Result<()> {
    let Some(error) = response
        .error()
        .filter(|error| error.code == "cleanup_incomplete")
    else {
        return Ok(());
    };
    if !matches!(report.stderr.as_bytes().last(), None | Some(b'\n')) {
        writeln!(stderr)?;
    }
    writeln!(
        stderr,
        "soma: {}: {} (instance {})",
        error.code,
        error.message,
        report.instance_id.as_str()
    )
}

fn render_failure(response: &Response, stderr: &mut impl Write) -> io::Result<()> {
    let error = response
        .error()
        .expect("a response without a result always has an error");
    write!(stderr, "soma: {}: {}", error.code, error.message)?;
    // A sandbox that may still be there can only be destroyed by its name.
    if error.code == "cleanup_incomplete"
        && let Some(receipt) = response.receipt()
    {
        write!(stderr, " (instance {})", receipt.instance_id().as_str())?;
    }
    writeln!(stderr)
}

const fn doctor_status(status: DoctorStatus) -> &'static str {
    match status {
        DoctorStatus::ProbePassed => "probe passed",
        DoctorStatus::ProbeFailed => "probe failed",
        DoctorStatus::Unsupported => "unsupported",
    }
}

const fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

const fn capability(state: CapabilityState) -> &'static str {
    match state {
        CapabilityState::Compiled => "compiled",
        CapabilityState::Unavailable => "unavailable",
    }
}

const fn base64_encoded_length(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

/// Prints one resize as the two numbers that are true now.
fn render_resize(report: &crate::model::ResizeReport, stdout: &mut impl Write) -> io::Result<()> {
    writeln!(stdout, "{}", report.instance_id.as_str())?;
    writeln!(
        stdout,
        "cpu: {:?} applied {} of {}",
        report.cpu.state, report.cpu.applied, report.cpu.booted
    )?;
    writeln!(
        stdout,
        "memory: {:?} total {} MiB (booted {}, plugged {}, ceiling {})",
        report.memory.state,
        report.memory.total_mb,
        report.memory.booted_mb,
        report.memory.plugged_mb,
        report.memory.ceiling_mb
    )
}

#[cfg(test)]
mod tests;
