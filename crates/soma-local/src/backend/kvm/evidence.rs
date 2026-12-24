//! What a caller is told it received, and how a guest result becomes a portable one.

use serde::{Deserialize, Serialize};
use soma::{
    CommandObservation, CommandStatus, CommandTimes, DnsPolicy, EffectiveNetwork, EffectiveShape,
    EgressPolicy, ExecutionRequest, NetworkAttachment, NetworkPolicy, Observation,
    ObservationUnavailable, ObservedOutput, PortActivationClass,
};
use soma_guest::{CommandContext, GuestCommand, TerminalStatus};

use super::network::Egress;

/// The shape a caller is told it received.
///
/// The vCPU count is the one the Generation's machine was actually built with, and the memory is
/// the amount the restore registered with KVM, so both are observed rather than echoed back from
/// the request. Storage is the capacity of the private block backend whose agreement with the
/// captured device state was checked before the guest could reach Ready.
pub(super) fn effective_shape(memory_mib: u64, vcpus: u16, storage_mib: u64) -> EffectiveShape {
    EffectiveShape::new(
        Observation::Observed(vcpus),
        Observation::Observed(memory_mib),
        Observation::Observed(storage_mib),
    )
    .unwrap_or_else(|_| {
        EffectiveShape::new(
            Observation::Unavailable(ObservationUnavailable::NotVerified),
            Observation::Unavailable(ObservationUnavailable::NotVerified),
            Observation::Unavailable(ObservationUnavailable::NotVerified),
        )
        .expect("an entirely unavailable shape is always valid")
    })
}

/// The network a caller is told it received.
///
/// Every dimension is observed rather than unverified, because each is a fact this process
/// established: an Instance that asked for no egress holds the link-down device and reaches
/// nothing, and an Instance the broker leased a bundle to holds exactly the address the broker
/// leased under exactly the policy the broker admitted. Reporting a request's policy back as
/// effective would describe what was asked for rather than what was given.
pub(super) fn effective_network(egress: &Egress, policy: &NetworkPolicy) -> EffectiveNetwork {
    let observed = match egress {
        Egress::Declined => EffectiveNetwork::new(
            Observation::Observed(NetworkAttachment::Detached),
            Observation::Observed(EgressPolicy::Denied),
            Observation::Observed(DnsPolicy::Denied),
            Observation::Observed(Vec::new()),
            Observation::Observed(Vec::new()),
            Observation::Observed(PortActivationClass::NotApplicable),
        ),
        Egress::Leased(lease) => EffectiveNetwork::new(
            Observation::Observed(NetworkAttachment::Attached),
            // A request that stated nothing was served the operator default, and that is what
            // the guest holds; reporting the request's silence would describe nothing.
            Observation::Observed(match policy.egress() {
                EgressPolicy::Unspecified => EgressPolicy::PublicInternet,
                stated => stated,
            }),
            Observation::Observed(match policy.dns() {
                DnsPolicy::Unspecified => DnsPolicy::System,
                stated => stated.clone(),
            }),
            Observation::Observed(lease.addresses()),
            Observation::Observed(Vec::new()),
            Observation::Observed(PortActivationClass::NotApplicable),
        ),
    };
    observed.unwrap_or_else(|_| EffectiveNetwork::unavailable(ObservationUnavailable::NotVerified))
}

/// One command lowered to the values a guest agent accepts.
///
/// The lowering happens on the side that was asked, whether or not the machine is in this
/// process, so a request no guest could accept is refused before any other process is addressed.
pub(in crate::backend::kvm) struct CommandParts {
    pub(in crate::backend::kvm) program: Vec<u8>,
    pub(in crate::backend::kvm) arguments: Vec<Vec<u8>>,
    pub(in crate::backend::kvm) timeout_ms: u32,
    pub(in crate::backend::kvm) max_output_bytes: u64,
    pub(in crate::backend::kvm) context: WireContext,
}

/// The environment, working directory, user, and standard input of one command, in the form that
/// crosses to a resident host and rebuilds a guest context.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::backend::kvm) struct WireContext {
    pub(in crate::backend::kvm) environment: Vec<(Vec<u8>, Vec<u8>)>,
    pub(in crate::backend::kvm) working_directory: Option<Vec<u8>>,
    pub(in crate::backend::kvm) user: Option<Vec<u8>>,
    pub(in crate::backend::kvm) stdin: Vec<u8>,
}

impl WireContext {
    pub(in crate::backend::kvm) fn is_empty(&self) -> bool {
        self.environment.is_empty()
            && self.working_directory.is_none()
            && self.user.is_none()
            && self.stdin.is_empty()
    }

    fn from_portable(context: &soma::CommandContext) -> Self {
        Self {
            environment: context
                .environment()
                .iter()
                .map(|(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec()))
                .collect(),
            working_directory: context
                .working_directory()
                .map(|path| path.as_bytes().to_vec()),
            user: context.user().map(|user| user.as_bytes().to_vec()),
            stdin: context.stdin().to_vec(),
        }
    }

    /// The guest command carrying this context, which re-checks every bound the guest enforces.
    ///
    /// An empty context leaves the command exactly as `GuestCommand::new` built it.
    pub(in crate::backend::kvm) fn apply(
        self,
        command: GuestCommand,
    ) -> Result<GuestCommand, soma_guest::Error> {
        if self.is_empty() {
            return Ok(command);
        }
        command.with_context(CommandContext {
            environment: self.environment,
            working_directory: self.working_directory,
            user: self.user,
            stdin: self.stdin,
        })
    }
}

pub(super) fn command_parts(request: &ExecutionRequest<'_>) -> Option<CommandParts> {
    let command = request.command();
    let limits = request.limits();
    Some(CommandParts {
        program: command.executable().as_bytes().to_vec(),
        arguments: command
            .arguments()
            .iter()
            .map(|argument| argument.as_bytes().to_vec())
            .collect(),
        timeout_ms: u32::try_from(limits.timeout_ms()).ok()?,
        max_output_bytes: limits.max_output_bytes(),
        context: WireContext::from_portable(command.context()),
    })
}

/// The portable status for a command the guest agent reported the end of.
///
/// `ExecFailed` means the program never started: the agent answered and had nothing to run, so
/// the invocation is refused rather than a process described. Reporting it as an exit code would
/// call a command that never ran one that ran and finished, and reporting nothing at all leaves
/// the engine unable to tell a refusal from a lost machine. `AgentFailed` is the agent itself
/// failing, which no status describes, so it becomes a guest failure. An invocation the agent
/// refused is not that and does not come here: the session reports it as a refusal.
pub(super) const fn command_status(status: TerminalStatus) -> Option<CommandStatus> {
    match status {
        TerminalStatus::Exited(code) => Some(CommandStatus::Exited { code }),
        TerminalStatus::Signaled(signal) => Some(CommandStatus::Signaled {
            signal: Some(signal as i32),
        }),
        TerminalStatus::TimedOut => Some(CommandStatus::TimedOut),
        TerminalStatus::OutputLimit => Some(CommandStatus::OutputLimitExceeded),
        TerminalStatus::ExecFailed(errno) => Some(CommandStatus::SpawnFailed { errno }),
        TerminalStatus::AgentFailed(_) => None,
    }
}

pub(super) fn observation(
    request: &ExecutionRequest<'_>,
    status: CommandStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    times: CommandTimes,
) -> CommandObservation {
    let output = observed_output(status, stdout, stderr);
    CommandObservation::new(
        request.operation_id().clone(),
        request.instance_id().clone(),
        status,
        output,
        times,
    )
}

/// What the guest's kept bytes say was observed.
///
/// The guest bounds the combined allowance and returns exactly what it kept, so a command that
/// finished observed the lengths of its bytes. One the guest stopped at the allowance offered at
/// least one byte more than it kept, and only a count above the allowance says so: reporting the
/// kept lengths as observed made the engine read the stop as evidence that contradicts itself,
/// answer `evidence_mismatch`, and release the machine (SOMA#213). The guest does not say which
/// stream offered the byte past the allowance, so it is counted on stdout, or on stderr when the
/// command wrote nothing to stdout.
pub(super) fn observed_output(
    status: CommandStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
) -> ObservedOutput {
    let mut observed_stdout = stdout.len() as u64;
    let mut observed_stderr = stderr.len() as u64;
    if matches!(status, CommandStatus::OutputLimitExceeded) {
        if stdout.is_empty() && !stderr.is_empty() {
            observed_stderr += 1;
        } else {
            observed_stdout += 1;
        }
    }
    ObservedOutput::new(stdout, observed_stdout, stderr, observed_stderr)
}

#[cfg(test)]
#[path = "evidence_output_tests.rs"]
mod output_tests;

#[cfg(test)]
mod shape_tests {
    use soma::Observation;

    use super::effective_shape;

    #[test]
    fn a_restored_machine_reports_all_three_shape_dimensions() {
        let effective = effective_shape(1024, 1, 10_240);
        assert_eq!(effective.vcpu_count(), &Observation::Observed(1));
        assert_eq!(effective.memory_mib(), &Observation::Observed(1024));
        assert_eq!(effective.storage_mib(), &Observation::Observed(10_240));
    }
}

#[cfg(test)]
mod context_tests {
    use soma_guest::GuestCommand;

    use super::WireContext;

    fn command() -> GuestCommand {
        GuestCommand::new(b"/bin/true".to_vec(), Vec::new(), 30_000, 1 << 20).expect("command")
    }

    fn context() -> WireContext {
        WireContext {
            environment: vec![(b"A".to_vec(), b"1".to_vec()), (b"B".to_vec(), Vec::new())],
            working_directory: Some(b"/work".to_vec()),
            user: Some(b"dev".to_vec()),
            stdin: b"in".to_vec(),
        }
    }

    #[test]
    fn an_empty_context_leaves_the_command_as_built() {
        let applied = WireContext::default().apply(command()).expect("applies");
        assert_eq!(applied, command());
        assert!(applied.environment().is_empty() && applied.stdin().is_empty());
    }

    #[test]
    fn a_context_reaches_the_guest_command_in_the_callers_order() {
        let applied = context().apply(command()).expect("applies");
        assert_eq!(applied.environment().len(), 2);
        assert_eq!(&*applied.environment()[0].0, b"A");
        assert_eq!(applied.working_directory(), Some(&b"/work"[..]));
        assert_eq!(applied.user(), Some(&b"dev"[..]));
        assert_eq!(applied.stdin(), b"in");
    }

    #[test]
    fn a_context_the_guest_would_refuse_is_refused_before_any_machine_is_asked() {
        let mut relative = context();
        relative.working_directory = Some(b"relative".to_vec());
        assert!(relative.apply(command()).is_err());
        let mut named = context();
        named.environment = vec![(b"A=B".to_vec(), b"1".to_vec())];
        assert!(named.apply(command()).is_err());
    }
}
