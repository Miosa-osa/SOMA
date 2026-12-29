//! Turning the five terminal subcommands into the facade's terminal request.

use soma::{InstanceId, PtyMachineRequest, PtyOperation};

use crate::cli::{PtyArgs, PtyCommand, PtyTargetArgs};

use super::{PreparedOperation, RequestError, file::read_host_file, operation_id};

pub(super) fn prepare(arguments: PtyArgs) -> Result<PreparedOperation, RequestError> {
    let (target, operation) = match arguments.command {
        PtyCommand::Open(arguments) => (
            arguments.target,
            PtyOperation::Open {
                columns: arguments.columns,
                rows: arguments.rows,
            },
        ),
        PtyCommand::Resize(arguments) => (
            arguments.target,
            PtyOperation::Resize {
                columns: arguments.columns,
                rows: arguments.rows,
            },
        ),
        PtyCommand::Write(arguments) => {
            let bytes = read_host_file(&arguments.input_file, soma::MAX_PTY_CHUNK_BYTES)?;
            (arguments.target, PtyOperation::Write { bytes })
        }
        PtyCommand::Read(arguments) => (
            arguments.target,
            PtyOperation::Read {
                wait_millis: arguments.wait_ms,
            },
        ),
        PtyCommand::Close(target) => (target, PtyOperation::Close),
    };
    operation.check().map_err(|_| RequestError::Terminal)?;
    let instance_id = instance(&target)?;
    Ok(PreparedOperation::Pty {
        request: PtyMachineRequest::new(
            operation_id(target.operation_id)?,
            instance_id.clone(),
            operation,
        ),
        instance_id,
    })
}

fn instance(target: &PtyTargetArgs) -> Result<InstanceId, RequestError> {
    InstanceId::new(target.instance_id.clone()).map_err(|_| RequestError::Identity)
}
