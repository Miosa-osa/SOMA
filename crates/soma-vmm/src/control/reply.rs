use crate::{Executed, Failure, InstanceId, Milestone, Ready, Stopped};

use super::field::hex;

/// One reply packet a jailed worker sends back.
///
/// A reply borrows the receipt the Machine produced rather than copying it, so the wire form
/// can never disagree with the contract value it reports.
/// Contract enumerations are named by their variant, which is also how
/// [`Failure`](crate::Failure) displays itself.
#[derive(Clone, Copy, Debug)]
pub enum Reply<'a> {
    Ready(&'a Ready),
    Executed(&'a Executed),
    Stopped(&'a Stopped),
    Paused(InstanceId),
    Resumed(InstanceId),
    /// The memory device's level after the request, or why it refused.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Memory(Result<crate::sandbox::MemoryLevel, crate::sandbox::MemoryError>),
    /// A confirmed workspace outcome for the addressed Instance.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Workspace(InstanceId, soma_guest::WorkspaceOutcome),
    /// A confirmed extra data-volume status for the addressed Instance and slot (`0..4`).
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    ExtraVolume(InstanceId, u8, soma_guest::ExtraVolumeStatus),
    /// The digest of a finished capture, and what its guest did.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Checkpointed(InstanceId, [u8; 32], &'a soma::CheckpointGuest),
    CheckpointUnconfirmed,
    FileComplete(InstanceId),
    Failure(&'a Failure),
    /// One bounded window of a completed command's output.
    Output(&'a [u8]),
    /// One chunk of a streaming command's output, sent before the command has ended.
    Chunk(super::OutputStream, &'a [u8]),
    /// One bounded terminal answer.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Pty(&'a soma::PtyAnswer),
    /// The identity-free Generation was restored and parked with vCPUs paused awaiting claim.
    Prepared,
    /// The source machine was captured into the files that came with the request.
    Captured,
    /// The seccomp filter now denies every startup-only syscall.
    Sealed,
    /// The next checkpoint recovery may skip reading the attested artifact.
    ArtifactAttested,
    /// The request was not performed and Machine state did not change.
    Rejected(&'a str),
}

impl Reply<'_> {
    /// Encodes one worker reply into its bounded textual packet.
    ///
    /// # Panics
    ///
    /// Panics only if the typed terminal answer cannot be serialized by `serde_json`.
    /// Every field in that closed contract is serializable, so this indicates a programming
    /// error introduced alongside a future contract change rather than hostile input.
    #[must_use]
    pub fn encode(&self) -> String {
        match self {
            Self::Ready(ready) => format!(
                "ready operation={} instance={} generation={} milestones={}",
                hex(ready.operation_id().as_bytes()),
                hex(ready.instance_id().as_bytes()),
                hex(ready.generation_id().as_bytes()),
                milestones(ready.milestones()),
            ),
            Self::Executed(executed) => format!(
                "executed operation={} instance={} status={} stdout={} stderr={}",
                hex(executed.operation_id().as_bytes()),
                hex(executed.instance_id().as_bytes()),
                executed.status().token(),
                executed.stdout().len(),
                executed.stderr().len(),
            ),
            Self::Paused(instance) => format!("paused instance={}", hex(instance.as_bytes())),
            Self::Resumed(instance) => format!("resumed instance={}", hex(instance.as_bytes())),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Memory(answer) => super::memory::encode(answer),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Workspace(instance, outcome) => {
                format!("workspace {} {}", hex(instance.as_bytes()), *outcome as u8)
            }
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::ExtraVolume(instance, slot, status) => format!(
                "extra_volume {} {slot} {}",
                hex(instance.as_bytes()),
                *status as u8
            ),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Checkpointed(instance, digest, guest) => format!(
                "checkpointed {} {} {}",
                hex(instance.as_bytes()),
                hex(digest),
                hex(&serde_json::to_vec(guest).expect("a closed set of words serializes")),
            ),
            Self::CheckpointUnconfirmed => "checkpoint_unconfirmed".to_owned(),
            Self::FileComplete(instance) => {
                format!("file_complete instance={}", hex(instance.as_bytes()))
            }
            Self::Stopped(stopped) => format!(
                "stopped operation={} instance={} acknowledged={} forced={} cleanup={:?} \
                 milestones={}",
                hex(stopped.operation_id().as_bytes()),
                hex(stopped.instance_id().as_bytes()),
                stopped.guest_acknowledged(),
                stopped.forced(),
                stopped.cleanup(),
                milestones(stopped.milestones()),
            ),
            Self::Failure(failure) => format!(
                "failure kind={} phase={:?} recovery={:?} cleanup={:?} milestones={}",
                failure.kind().name(),
                failure.phase(),
                failure.recovery(),
                failure.cleanup(),
                milestones(failure.milestones()),
            ),
            Self::Output(bytes) => format!("output {}", hex(bytes)),
            Self::Chunk(stream, bytes) => format!("chunk {} {}", stream.token(), hex(bytes)),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Self::Pty(answer) => format!(
                "pty {}",
                hex(&serde_json::to_vec(answer).expect("terminal answer serializes"))
            ),
            Self::Prepared => "prepared".to_owned(),
            Self::Captured => "captured".to_owned(),
            Self::Sealed => "sealed".to_owned(),
            Self::ArtifactAttested => "artifact_attested".to_owned(),
            Self::Rejected(reason) => format!("rejected {reason}"),
        }
    }
}

/// The milestone trail, comma separated, or `none` when the outcome reached no milestone.
fn milestones(reached: &[Milestone]) -> String {
    if reached.is_empty() {
        return "none".to_owned();
    }
    reached
        .iter()
        .map(|milestone| format!("{milestone:?}"))
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DeclaredDevices, DiskBytes, Generation, GenerationId, InstanceId, Launch, Machine,
        MachineSpec, MemoryBytes, OperationId, VcpuCount,
    };

    fn launch() -> Launch {
        let machine = MachineSpec::new(
            VcpuCount::new(1).expect("vcpus"),
            MemoryBytes::new(1 << 30).expect("memory"),
            DiskBytes::new(1 << 32).expect("disk"),
        );
        Launch::new(
            OperationId::new([1; 16]).expect("operation"),
            InstanceId::new([2; 16]).expect("instance"),
            Generation::new(
                GenerationId::new([3; 32]).expect("generation"),
                machine,
                DeclaredDevices::new(true, true),
            ),
        )
    }

    #[test]
    fn a_failure_reply_names_its_kind_phase_and_recovery() {
        let failure = Machine::new().launch(launch()).expect_err("no platform");
        assert_eq!(
            Reply::Failure(&failure).encode(),
            "failure kind=GenerationVerificationFailed phase=ArtifactVerification \
             recovery=RepairHost cleanup=Complete \
             milestones=RequestAccepted,RollbackStarted,CleanupCompleted"
        );
    }

    #[test]
    fn output_windows_cross_as_hexadecimal_bytes() {
        assert_eq!(
            Reply::Output(b"soma-ok\n").encode(),
            "output 736f6d612d6f6b0a"
        );
        assert_eq!(Reply::Output(b"").encode(), "output ");
    }

    #[test]
    fn fixed_replies_are_single_words() {
        assert_eq!(Reply::Sealed.encode(), "sealed");
        assert_eq!(
            Reply::Rejected("unknown request").encode(),
            "rejected unknown request"
        );
    }
}
