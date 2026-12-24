//! Proof that a worker and its supervisor come from one installed release.
//!
//! No request or reply packet carries a version, because the two ends are meant to be one
//! release. Nothing enforced that: the worker is a separate file the supervisor is told the path
//! of, and an installer can replace either file without the other. A supervisor would then drive
//! a worker whose packets mean something else.
//!
//! The worker therefore states what it is in the first packet it sends, after its attestation,
//! and the supervisor refuses to ask anything of a worker that states something else. The
//! protocol number alone is not enough, because a layout has changed without the number
//! changing, so the release and the source commit are compared as well.

use std::sync::OnceLock;

use soma_version::{Build, Source};

use super::CONTROL_PROTOCOL_VERSION;

/// The key of the first identity line, which also marks where the attestation ends.
const PROTOCOL_KEY: &str = "vmm_control=";
const RELEASE_KEY: &str = "vmm_release=";
const BUILD_KEY: &str = "vmm_build=";

/// What a worker says it is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkerIdentity {
    /// The control protocol version the worker speaks.
    pub protocol: u16,
    /// The release version the worker was built as.
    pub release: String,
    /// The source the worker was built from; see [`build_identity`].
    pub build: String,
}

/// Why a worker is not the one this supervisor was installed with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PairingError {
    /// The packet states no identity: the worker predates this check.
    Unstated,
    /// The identity lines are not the three this protocol defines.
    Malformed,
    /// The worker speaks another control protocol version.
    Protocol,
    /// The worker was built as another release.
    Release,
    /// The worker was built from another commit, or from a tree that differed from it.
    Build,
}

impl PairingError {
    /// One word for a log line.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Unstated => "unstated",
            Self::Malformed => "malformed",
            Self::Protocol => "control-protocol",
            Self::Release => "release",
            Self::Build => "build",
        }
    }
}

/// The source identity two builds are compared by: the full commit, marked when the tree differed.
///
/// A build that was not told its commit states `unknown`, and two such builds compare equal:
/// they are development builds nothing can tell apart, and the protocol and release still must
/// match.
#[must_use]
pub fn build_identity(build: &Build) -> String {
    match build.source() {
        Source::Dirty => format!("{}-dirty", build.commit()),
        Source::Clean | Source::Unknown => build.commit().to_owned(),
    }
}

static SUPERVISOR_BUILD: OnceLock<String> = OnceLock::new();

/// Records the build of the binary that supervises workers in this process.
///
/// A library cannot read the commit its binary was built from, so the binary says it once at
/// start. Only the first call counts. A process that never calls this compares the protocol and
/// the release of a worker and not its commit.
pub fn declare_supervisor_build(build: &Build) {
    let _ = SUPERVISOR_BUILD.set(build_identity(build));
}

/// The build [`declare_supervisor_build`] recorded, if any.
#[must_use]
pub fn supervisor_build() -> Option<&'static str> {
    SUPERVISOR_BUILD.get().map(String::as_str)
}

impl WorkerIdentity {
    /// The identity of a worker compiled as `build`.
    #[must_use]
    pub fn of(build: &Build) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL_VERSION,
            release: build.release().to_owned(),
            build: build_identity(build),
        }
    }

    /// The three lines a worker appends to its attestation.
    #[must_use]
    pub fn encode(&self) -> String {
        format!(
            "{PROTOCOL_KEY}{}\n{RELEASE_KEY}{}\n{BUILD_KEY}{}\n",
            self.protocol, self.release, self.build
        )
    }

    /// Splits a worker's first packet into its attestation and the identity that follows it.
    ///
    /// # Errors
    ///
    /// Returns [`PairingError::Unstated`] when no identity follows the attestation, and
    /// [`PairingError::Malformed`] when what follows is not exactly the three lines.
    pub fn split(packet: &str) -> Result<(&str, Self), PairingError> {
        let at = if packet.starts_with(PROTOCOL_KEY) {
            0
        } else {
            packet
                .find(&format!("\n{PROTOCOL_KEY}"))
                .map(|newline| newline + 1)
                .ok_or(PairingError::Unstated)?
        };
        let (attestation, stated) = packet.split_at(at);
        let mut lines = stated.strip_suffix('\n').unwrap_or(stated).split('\n');
        let mut value = |key: &str| {
            lines
                .next()
                .and_then(|line| line.strip_prefix(key))
                .filter(|value| !value.is_empty())
                .ok_or(PairingError::Malformed)
        };
        let protocol = value(PROTOCOL_KEY)?;
        let release = value(RELEASE_KEY)?.to_owned();
        let build = value(BUILD_KEY)?.to_owned();
        if lines.next().is_some() || !protocol.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(PairingError::Malformed);
        }
        Ok((
            attestation,
            Self {
                protocol: protocol.parse().map_err(|_| PairingError::Malformed)?,
                release,
                build,
            },
        ))
    }

    /// Whether this worker is the one a supervisor of this build was installed with.
    ///
    /// `supervisor_build` is what the supervising binary declared, or `None` when it declared
    /// nothing, in which case the commit is not compared.
    ///
    /// # Errors
    ///
    /// Returns the first of protocol, release and build that differs.
    pub fn paired_with(&self, supervisor_build: Option<&str>) -> Result<(), PairingError> {
        if self.protocol != CONTROL_PROTOCOL_VERSION {
            return Err(PairingError::Protocol);
        }
        if self.release != soma_version::RELEASE {
            return Err(PairingError::Release);
        }
        match supervisor_build {
            Some(build) if build != self.build => Err(PairingError::Build),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "2ec3789c4f1a8e9d0b1c2d3e4f5a6b7c8d9e0f1a";
    const OTHER: &str = "9ec3789c4f1a8e9d0b1c2d3e4f5a6b7c8d9e0f1a";
    const ATTESTATION: &str = "pid=1\nuid=60001\n";

    fn built(commit: &'static str, source: &'static str) -> Build {
        Build::from_environment(Some(commit), None, Some(source))
    }

    #[test]
    fn a_worker_of_the_same_build_is_paired_and_its_attestation_is_returned_untouched() {
        let worker = WorkerIdentity::of(&built(COMMIT, "clean"));
        let packet = format!("{ATTESTATION}{}", worker.encode());

        let (attestation, stated) = WorkerIdentity::split(&packet).expect("an identity");

        assert_eq!(attestation, ATTESTATION);
        assert_eq!(stated, worker);
        assert_eq!(stated.paired_with(Some(COMMIT)), Ok(()));
        assert_eq!(stated.paired_with(None), Ok(()));
    }

    #[test]
    fn a_worker_from_another_commit_release_or_protocol_is_refused() {
        let worker = WorkerIdentity::of(&built(COMMIT, "clean"));
        assert_eq!(worker.paired_with(Some(OTHER)), Err(PairingError::Build));
        // The same commit with local changes is not the commit.
        let dirty = WorkerIdentity::of(&built(COMMIT, "dirty"));
        assert_eq!(dirty.paired_with(Some(COMMIT)), Err(PairingError::Build));
        let newer = WorkerIdentity {
            protocol: CONTROL_PROTOCOL_VERSION + 1,
            ..worker.clone()
        };
        assert_eq!(newer.paired_with(Some(COMMIT)), Err(PairingError::Protocol));
        // A worker from before the file requests of version 4 does not know them.
        let older = WorkerIdentity {
            protocol: 3,
            ..worker.clone()
        };
        assert_eq!(older.paired_with(Some(COMMIT)), Err(PairingError::Protocol));
        let other_release = WorkerIdentity {
            release: "0.0.1".to_owned(),
            ..worker
        };
        assert_eq!(
            other_release.paired_with(Some(COMMIT)),
            Err(PairingError::Release)
        );
    }

    #[test]
    fn a_packet_without_an_identity_or_with_a_damaged_one_is_refused() {
        assert_eq!(
            WorkerIdentity::split(ATTESTATION),
            Err(PairingError::Unstated)
        );
        let worker = WorkerIdentity::of(&Build::unknown()).encode();
        for damaged in [
            format!("{ATTESTATION}vmm_control=3\n"),
            format!("{ATTESTATION}vmm_control=x\nvmm_release=1\nvmm_build=unknown\n"),
            format!("{ATTESTATION}vmm_control=+3\nvmm_release=1\nvmm_build=unknown\n"),
            format!("{ATTESTATION}vmm_control=3\nvmm_build=unknown\nvmm_release=1\n"),
            format!("{ATTESTATION}{worker}extra=1\n"),
            format!("{ATTESTATION}vmm_control=3\nvmm_release=\nvmm_build=unknown\n"),
        ] {
            assert_eq!(
                WorkerIdentity::split(&damaged),
                Err(PairingError::Malformed),
                "{damaged:?}"
            );
        }
    }
}
