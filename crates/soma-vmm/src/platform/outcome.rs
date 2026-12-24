use crate::{ExitStatus, FailureKind, Recovery};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PlatformFailure {
    recovery: Recovery,
    refusal: Option<FailureKind>,
}

impl PlatformFailure {
    pub(crate) const fn new(recovery: Recovery) -> Self {
        Self {
            recovery,
            refusal: None,
        }
    }

    /// A command that certainly started no process, or a pause that was taken back, on a machine
    /// that serves on, by the kind its caller reads. Every other failure is an outcome
    /// nobody can vouch for.
    #[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
    pub(crate) const fn refused(kind: FailureKind) -> Self {
        Self {
            recovery: Recovery::DoNotRetry,
            refusal: Some(kind),
        }
    }

    pub(crate) const fn refusal(self) -> Option<FailureKind> {
        self.refusal
    }

    pub(crate) const fn recovery(self) -> Recovery {
        self.recovery
    }
}

pub(crate) struct PlatformExecution {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl PlatformExecution {
    /// One command that ran to a terminal status.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) const fn completed(status: ExitStatus, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        Self {
            status,
            stdout,
            stderr,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(status: ExitStatus, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        Self {
            status,
            stdout,
            stderr,
        }
    }

    /// Hands the retained output to `sink`, stdout first, in chunks no larger than the guest
    /// protocol's own.
    pub(crate) fn replay(&self, sink: &mut dyn FnMut(crate::control::OutputStream, &[u8])) {
        const CHUNK: usize = 4_096;
        for chunk in self.stdout.chunks(CHUNK) {
            sink(crate::control::OutputStream::Stdout, chunk);
        }
        for chunk in self.stderr.chunks(CHUNK) {
            sink(crate::control::OutputStream::Stderr, chunk);
        }
    }

    pub(crate) fn into_parts(self) -> (ExitStatus, Vec<u8>, Vec<u8>) {
        (self.status, self.stdout, self.stderr)
    }
}

pub(crate) struct PlatformStop {
    guest_acknowledged: bool,
    forced: bool,
}

impl PlatformStop {
    /// One machine that released everything it owned.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub(crate) const fn released(guest_acknowledged: bool, forced: bool) -> Self {
        Self {
            guest_acknowledged,
            forced,
        }
    }

    #[cfg(test)]
    pub(crate) const fn for_test(guest_acknowledged: bool, forced: bool) -> Self {
        Self {
            guest_acknowledged,
            forced,
        }
    }

    pub(crate) const fn guest_acknowledged(&self) -> bool {
        self.guest_acknowledged
    }

    pub(crate) const fn forced(&self) -> bool {
        self.forced
    }
}
