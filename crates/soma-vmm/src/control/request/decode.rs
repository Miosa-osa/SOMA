//! Parsing one control request packet, field by named field.
//!
//! Every value is checked by the contract constructor it feeds rather than by this module, so
//! a request that decodes is always one the Machine may be asked to perform.

use std::num::NonZeroU64;

use crate::{
    Argument, Execute, ExecuteContext, ExecutionLimits, InstanceId, OperationId, OutputBytes,
    Program, Stop, TimeoutMillis,
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use super::super::PtyRequest;
use super::super::{
    ControlError,
    field::{bytes, extra_volume_slot, identifier, number, untagged},
    window::{OutputStream, OutputWindow},
};
use super::Request;

pub(super) use super::super::field::end;

pub(in crate::control) mod attestation;
mod launch;

pub(super) use launch::{decode_generation, decode_launch};

pub(super) fn volume_capacity(token: Option<&str>) -> Result<NonZeroU64, ControlError> {
    NonZeroU64::new(number(token, "volume capacity")?)
        .ok_or(ControlError::InvalidValue("volume capacity"))
}

pub(super) fn decode_shutdown<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<Request, ControlError> {
    let status = number(tokens.next(), "exit status")?;
    end(tokens).map(|()| Request::Shutdown(status))
}

pub(super) fn decode_output<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<Request, ControlError> {
    let operation = OperationId::new(identifier(tokens.next(), "operation")?)
        .map_err(|_| ControlError::InvalidValue("operation"))?;
    let stream = tokens
        .next()
        .and_then(OutputStream::from_token)
        .ok_or(ControlError::InvalidValue("stream"))?;
    let offset = number(tokens.next(), "offset")?;
    let length = number(tokens.next(), "length")?;
    end(tokens)?;
    OutputWindow::new(operation, stream, offset, length)
        .map(Request::Output)
        .ok_or(ControlError::InvalidValue("length"))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn decode_pty<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<Request, ControlError> {
    let operation = OperationId::new(identifier(tokens.next(), "operation")?)
        .map_err(|_| ControlError::InvalidValue("operation"))?;
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    let encoded = bytes(tokens.next(), "terminal operation")?;
    end(tokens)?;
    let terminal = serde_json::from_slice::<soma::PtyOperation>(&encoded)
        .map_err(|_| ControlError::InvalidValue("terminal operation"))?;
    terminal
        .check()
        .map_err(|_| ControlError::InvalidValue("terminal operation"))?;
    Ok(Request::Pty(PtyRequest::new(operation, instance, terminal)))
}

pub(super) fn decode_execute<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<Request, ControlError> {
    let operation = OperationId::new(identifier(tokens.next(), "operation")?)
        .map_err(|_| ControlError::InvalidValue("operation"))?;
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    let timeout = TimeoutMillis::new(number(tokens.next(), "timeout")?)
        .map_err(|_| ControlError::InvalidValue("timeout"))?;
    let output = OutputBytes::new(number(tokens.next(), "output")?)
        .map_err(|_| ControlError::InvalidValue("output"))?;
    let program = Program::new(bytes(tokens.next(), "program")?)
        .map_err(|_| ControlError::InvalidValue("program"))?;
    let mut arguments = Vec::new();
    for token in tokens.by_ref() {
        let argument = Argument::new(bytes(Some(token), "argument")?)
            .map_err(|_| ControlError::InvalidValue("argument"))?;
        arguments.push(argument);
    }
    let limits = ExecutionLimits::new(timeout, output);
    Execute::new(operation, instance, program, arguments, limits)
        .map(Request::Execute)
        .map_err(|_| ControlError::InvalidValue("arguments"))
}

/// The most arguments and environment pairs a packet may name, checked before any is read so a
/// hostile count cannot make the decoder allocate for fields the packet does not carry.
const MAX_ARGUMENT_COUNT: usize = 4_096;
const MAX_ENVIRONMENT_COUNT: usize = 64;

pub(super) fn decode_execute_in<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<Execute, ControlError> {
    let operation = OperationId::new(identifier(tokens.next(), "operation")?)
        .map_err(|_| ControlError::InvalidValue("operation"))?;
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    let timeout = TimeoutMillis::new(number(tokens.next(), "timeout")?)
        .map_err(|_| ControlError::InvalidValue("timeout"))?;
    let output = OutputBytes::new(number(tokens.next(), "output")?)
        .map_err(|_| ControlError::InvalidValue("output"))?;
    let program = Program::new(untagged(tokens.next(), "program")?)
        .map_err(|_| ControlError::InvalidValue("program"))?;
    let argument_count: usize = number(tokens.next(), "argument count")?;
    if argument_count > MAX_ARGUMENT_COUNT {
        return Err(ControlError::InvalidValue("argument count"));
    }
    let mut arguments = Vec::with_capacity(argument_count.min(64));
    for _ in 0..argument_count {
        arguments.push(
            Argument::new(untagged(tokens.next(), "argument")?)
                .map_err(|_| ControlError::InvalidValue("argument"))?,
        );
    }
    let environment_count: usize = number(tokens.next(), "environment count")?;
    if environment_count > MAX_ENVIRONMENT_COUNT {
        return Err(ControlError::InvalidValue("environment count"));
    }
    let mut environment = Vec::with_capacity(environment_count);
    for _ in 0..environment_count {
        environment.push((
            untagged(tokens.next(), "environment name")?,
            untagged(tokens.next(), "environment value")?,
        ));
    }
    let mut optional = |field: &'static str| match tokens.next() {
        Some("-") => Ok(None),
        token => untagged(token, field).map(Some),
    };
    let working_directory = optional("working directory")?;
    let user = optional("user")?;
    let stdin = untagged(tokens.next(), "stdin")?;
    end(tokens)?;
    let context = ExecuteContext {
        environment,
        working_directory,
        user,
        stdin,
    };
    // A request that decodes is one the machine may be asked to run, so the guest's own bounds
    // are applied here rather than discovered when the command is built.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    soma_guest::GuestCommand::new(
        program.as_bytes().to_vec(),
        arguments
            .iter()
            .map(|argument| argument.as_bytes().to_vec())
            .collect(),
        timeout.get(),
        output.get(),
    )
    .and_then(|command| command.with_context(context.to_guest()))
    .map_err(|_| ControlError::InvalidValue("context"))?;
    let limits = ExecutionLimits::new(timeout, output);
    Execute::new(operation, instance, program, arguments, limits)
        .map(|execute| execute.with_context(context))
        .map_err(|_| ControlError::InvalidValue("arguments"))
}

pub(super) fn decode_stop<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<Request, ControlError> {
    let operation = OperationId::new(identifier(tokens.next(), "operation")?)
        .map_err(|_| ControlError::InvalidValue("operation"))?;
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    end(tokens)?;
    Ok(Request::Stop(Stop::new(operation, instance)))
}

pub(super) fn decode_instance<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<InstanceId, ControlError> {
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    end(tokens)?;
    Ok(instance)
}

/// `extra_volume_attach <instance> <slot> <0|1>`.
pub(super) fn decode_extra_volume_attach<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<Request, ControlError> {
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    let slot = extra_volume_slot(tokens.next())?;
    let read_only = match tokens.next() {
        Some("0") => false,
        Some("1") => true,
        Some(_) => return Err(ControlError::InvalidValue("read only")),
        None => return Err(ControlError::MissingField("read only")),
    };
    end(tokens)?;
    Ok(Request::AttachExtraVolume {
        instance,
        slot,
        read_only,
    })
}

/// `extra_volume_detach <instance> <slot>`.
pub(super) fn decode_extra_volume_detach<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<Request, ControlError> {
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    let slot = extra_volume_slot(tokens.next())?;
    end(tokens)?;
    Ok(Request::DetachExtraVolume { instance, slot })
}

/// `memory <instance>` reads the device; `memory <instance> <bytes>` asks it to plug that total.
pub(super) fn decode_memory<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<super::Request, ControlError> {
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    let requested = tokens
        .next()
        .map(|bytes| {
            bytes
                .parse::<u64>()
                .map_err(|_| ControlError::InvalidValue("memory bytes"))
        })
        .transpose()?;
    end(tokens)?;
    Ok(super::Request::Memory(instance, requested))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) fn decode_checkpoint<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<super::Request, ControlError> {
    let instance_id = identifier(tokens.next(), "instance")?;
    InstanceId::new(instance_id).map_err(|_| ControlError::InvalidValue("instance"))?;
    let candidate_id = identifier(tokens.next(), "candidate")?;
    let root_digest =
        soma_kvm::snapshot::Digest::from_bytes(identifier(tokens.next(), "root digest")?);
    let version = number(tokens.next(), "machine contract")?;
    let contract = soma_kvm::MachineContract::require(version)
        .map_err(|_| ControlError::InvalidValue("machine contract"))?;
    let (has_overlay, has_volume) = match tokens.next() {
        Some("0") => (false, false),
        Some("1") => (true, false),
        Some("2") => (false, true),
        Some("3") => (true, true),
        _ => return Err(ControlError::InvalidValue("checkpoint disks")),
    };
    let flush_millis = match tokens.next() {
        Some("-") => None,
        millis => Some(number(millis, "flush milliseconds")?),
    };
    end(tokens)?;
    let source = crate::sandbox::CheckpointSource {
        instance_id,
        candidate_id,
        root_digest,
        contract,
        has_overlay,
        has_volume,
    };
    Ok(super::Request::Checkpoint(source, flush_millis))
}
