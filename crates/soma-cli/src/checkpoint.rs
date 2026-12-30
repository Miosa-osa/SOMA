use crate::{cli::Cli, exit::ProcessExit};

pub fn execute(cli: &Cli) -> ProcessExit {
    execute_on_host(cli).unwrap_or_else(|refused| {
        let _ignored = super::eprintln_bounded(refused.message);
        refused.exit
    })
}

/// What an operator has to know about a workspace that came without the memory of its machine.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const COLD_WORKSPACE_NOTICE: &str = "soma: workspace imported without the memory of its machine; \
     files changed shortly before the checkpoint may be missing or incomplete";

/// Why a transfer did not happen, in the exit code and in one line for the operator.
struct Refused {
    exit: ProcessExit,
    message: &'static str,
}

impl From<ProcessExit> for Refused {
    fn from(exit: ProcessExit) -> Self {
        Self {
            exit,
            message: message(exit),
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn execute_on_host(cli: &Cli) -> Result<ProcessExit, Refused> {
    use std::io::{self, Write as _};

    use soma_local::{CheckpointArtifact, LocalRuntime, LocalRuntimeConfig};

    use crate::cli::{ExportArtifact, RootCommand};

    let owner = match &cli.command {
        RootCommand::CheckpointExport(args) => &args.owner,
        RootCommand::CheckpointImport(args) => &args.owner,
        _ => return Err(ProcessExit::Usage.into()),
    };
    let Some(state_root) = cli.state_root.as_ref() else {
        return Err(ProcessExit::Usage.into());
    };
    let owner = soma::MachineName::parse(owner).map_err(|_| ProcessExit::InvalidInput)?;
    let receipt = read_receipt()?;
    let config = LocalRuntimeConfig::discover(
        cli.backend.into(),
        cli.runtime.clone(),
        Some(state_root.clone()),
    )
    .map_err(|_| ProcessExit::InvalidInput)?
    .with_hosted_machines(true);
    let mut runtime = LocalRuntime::open(config).map_err(|_| ProcessExit::BackendFailure)?;
    let arguments = match &cli.command {
        RootCommand::CheckpointImport(args) => {
            if args.cold_workspace {
                let bad_input = |_| ProcessExit::InvalidInput;
                let target = soma_local::ColdWorkspaceTarget {
                    tenant: owner
                        .as_str()
                        .strip_prefix("t-")
                        .unwrap_or(owner.as_str())
                        .to_owned(),
                    instance: match args.destination_instance.as_ref() {
                        Some(value) => {
                            soma::InstanceId::new(value).map_err(|_| ProcessExit::InvalidInput)?
                        }
                        None => receipt.instance_id.clone(),
                    },
                    generation: soma::GenerationId::new(
                        args.destination_generation
                            .as_ref()
                            .ok_or(ProcessExit::InvalidInput)?,
                    )
                    .map_err(bad_input)?,
                    volume: args
                        .destination_volume
                        .clone()
                        .ok_or(ProcessExit::InvalidInput)?,
                    operation: soma::OperationId::new(
                        args.operation.as_ref().ok_or(ProcessExit::InvalidInput)?,
                    )
                    .map_err(|_| ProcessExit::InvalidInput)?,
                };
                runtime
                    .import_cold_workspace(&receipt, &args.bundle, &target)
                    .map_err(import_refusal)?;
                let _ignored = super::eprintln_bounded(COLD_WORKSPACE_NOTICE);
            } else if args.recover_absent {
                runtime
                    .recover_absent_checkpoint(&owner, &receipt, &args.bundle)
                    .map_err(checkpoint_failure)?;
            } else {
                runtime
                    .import_checkpoint(&owner, &receipt, &args.bundle)
                    .map_err(checkpoint_failure)?;
            }
            return Ok(ProcessExit::Success);
        }
        RootCommand::CheckpointExport(args) => args,
        _ => return Err(ProcessExit::Usage.into()),
    };
    let mut export = runtime
        .open_checkpoint_export(&owner, &receipt)
        .map_err(checkpoint_failure)?;
    let artifact = match arguments.artifact {
        ExportArtifact::State => CheckpointArtifact::State,
        ExportArtifact::Memory => CheckpointArtifact::Memory,
        ExportArtifact::Overlay => CheckpointArtifact::Overlay,
        ExportArtifact::Workspace => CheckpointArtifact::Workspace,
    };
    let mut output = io::stdout().lock();
    if export
        .write_artifact(artifact, &mut output)
        .map_err(|_| ProcessExit::BackendFailure)?
        .is_none()
    {
        return Err(ProcessExit::NotFound.into());
    }
    output.flush().map_err(|_| ProcessExit::BackendFailure)?;
    Ok(ProcessExit::Success)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn read_receipt() -> Result<soma_local::CheckpointReceipt, ProcessExit> {
    use std::io::{self, Read as _};

    const MAX_RECEIPT_BYTES: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_RECEIPT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ProcessExit::InvalidInput)?;
    if bytes.len() as u64 > MAX_RECEIPT_BYTES {
        return Err(ProcessExit::InvalidInput);
    }
    serde_json::from_slice(&bytes).map_err(|_| ProcessExit::InvalidInput)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const fn checkpoint_failure(error: soma_local::CheckpointFailure) -> ProcessExit {
    use soma_local::CheckpointFailure;
    match error {
        CheckpointFailure::NotFound => ProcessExit::NotFound,
        CheckpointFailure::CaptureRefused
        | CheckpointFailure::Paused
        | CheckpointFailure::MemoryPlugged
        | CheckpointFailure::VolumeNotAttached
        | CheckpointFailure::ExtraVolumesAttached => ProcessExit::Conflict,
        CheckpointFailure::Unsupported => ProcessExit::CapabilityUnavailable,
        CheckpointFailure::Unconfirmed => ProcessExit::CleanupUncertain,
        CheckpointFailure::Storage => ProcessExit::BackendFailure,
    }
}

/// A store that is full or busy is no fault of the receipt, and the import exits like every one a
/// host has no room for now. The store's one busy code also covers a destination that already owns
/// a volume, which no repeat gets past, so the message names both.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn import_refusal(refusal: soma_local::ImportRefusal) -> Refused {
    use soma_local::ImportRefusal;
    let message = match refusal {
        ImportRefusal::Checkpoint(failure) => return checkpoint_failure(failure).into(),
        ImportRefusal::NoSpace => "soma: the host's volume store has no room for the workspace",
        ImportRefusal::Busy | ImportRefusal::TooManyImports => {
            "soma: the host's volume store is busy, or the destination already owns a volume; \
             check the destination before sending the import again"
        }
        ImportRefusal::Unknown => return ProcessExit::NotFound.into(),
    };
    Refused {
        exit: ProcessExit::CapabilityUnavailable,
        message,
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn execute_on_host(cli: &Cli) -> Result<ProcessExit, Refused> {
    use crate::cli::RootCommand;
    match &cli.command {
        RootCommand::CheckpointExport(args) => {
            let _ = (&args.owner, args.artifact);
        }
        RootCommand::CheckpointImport(args) => {
            let _ = (
                &args.owner,
                &args.bundle,
                args.recover_absent,
                args.cold_workspace,
                &args.destination_generation,
                &args.destination_volume,
                &args.destination_instance,
                &args.operation,
            );
        }
        _ => {}
    }
    Err(ProcessExit::CapabilityUnavailable.into())
}

const fn message(exit: ProcessExit) -> &'static str {
    match exit {
        ProcessExit::Usage => "soma: checkpoint transfer requires an explicit --state-root",
        ProcessExit::InvalidInput => "soma: invalid checkpoint receipt or owner",
        ProcessExit::NotFound => "soma: checkpoint artifact unavailable for the recorded owner",
        ProcessExit::Conflict => "soma: checkpoint receipt does not match the capture",
        ProcessExit::CapabilityUnavailable => {
            "soma: checkpoint transfer requires an encrypted KVM host"
        }
        ProcessExit::CleanupUncertain => {
            "soma: checkpoint transfer could not acquire the restore lease"
        }
        _ => "soma: checkpoint transfer could not be verified",
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use soma_local::{CheckpointFailure, ImportRefusal};

    use super::{ProcessExit, import_refusal};

    #[test]
    fn a_full_or_busy_store_does_not_blame_the_receipt() {
        let said = |refusal| {
            let refused = import_refusal(refusal);
            (refused.exit, refused.message)
        };
        let receipt = said(ImportRefusal::Checkpoint(CheckpointFailure::CaptureRefused));
        assert_eq!(receipt.0, ProcessExit::Conflict);
        for (refusal, word) in [
            (ImportRefusal::NoSpace, "room"),
            (ImportRefusal::Busy, "busy"),
            (ImportRefusal::Busy, "destination already owns a volume"),
        ] {
            let (exit, message) = said(refusal);
            assert_eq!(exit, ProcessExit::CapabilityUnavailable);
            assert!(message.contains(word), "{message}");
        }
    }
}
