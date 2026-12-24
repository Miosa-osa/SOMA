use crate::{Error, OutputChunk, TerminalReport, TerminalStatus};

/// How much of one command's output allowance each stream has used.
///
/// It counts and keeps no byte: the guest side of an exchange is the guest's first process, which
/// must not hold a copy of what it has already sent.
pub(crate) struct OutputAccounting {
    allowance: u64,
    stdout: u64,
    stderr: u64,
}

impl OutputAccounting {
    pub(crate) const fn new(allowance: u64) -> Self {
        Self {
            allowance,
            stdout: 0,
            stderr: 0,
        }
    }

    pub(crate) fn push_stdout(&mut self, chunk: &OutputChunk) -> Result<(), ()> {
        self.stdout = push(self.allowance, self.stdout, self.stderr, chunk)?;
        Ok(())
    }

    pub(crate) fn push_stderr(&mut self, chunk: &OutputChunk) -> Result<(), ()> {
        self.stderr = push(self.allowance, self.stderr, self.stdout, chunk)?;
        Ok(())
    }

    pub(crate) fn report(&self, status: TerminalStatus) -> Result<TerminalReport, ()> {
        if status == TerminalStatus::OutputLimit && self.total()? != self.allowance {
            return Err(());
        }
        TerminalReport::new(
            status,
            u32::try_from(self.stdout).map_err(|_| ())?,
            u32::try_from(self.stderr).map_err(|_| ())?,
        )
        .map_err(|_| ())
    }

    pub(crate) fn validate(&self, report: TerminalReport) -> Result<(), ()> {
        if u64::from(report.stdout_bytes()) != self.stdout
            || u64::from(report.stderr_bytes()) != self.stderr
            || (report.status() == TerminalStatus::OutputLimit && self.total()? != self.allowance)
        {
            return Err(());
        }
        Ok(())
    }

    fn total(&self) -> Result<u64, ()> {
        self.stdout.checked_add(self.stderr).ok_or(())
    }
}

pub(crate) fn output_chunk(bytes: Vec<u8>) -> Result<OutputChunk, Error> {
    OutputChunk::new(bytes)
}

/// What a stream that has sent `sent` bytes has sent with `chunk`, within the allowance.
fn push(allowance: u64, sent: u64, other: u64, chunk: &OutputChunk) -> Result<u64, ()> {
    let sent = u64::try_from(chunk.as_bytes().len())
        .ok()
        .and_then(|length| sent.checked_add(length))
        .ok_or(())?;
    if sent.checked_add(other).ok_or(())? > allowance {
        return Err(());
    }
    Ok(sent)
}
