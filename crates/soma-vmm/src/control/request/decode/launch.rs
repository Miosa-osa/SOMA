//! Parsing launch, prepare, claim, recover, and fork payload fields, including hotplug and tuning.

use std::num::NonZeroU64;

use crate::{
    ContractVersion, DeclaredDevices, DiskBytes, Generation, GenerationId, HotplugBytes,
    InstanceId, Launch, MachineSpec, MemoryBytes, OperationId, VcpuCount,
};

use super::super::super::{
    ControlError,
    field::{end, identifier, number, tuning},
};

pub(in crate::control::request) fn decode_launch<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
    volume_capacity: Option<NonZeroU64>,
) -> Result<Launch, ControlError> {
    let operation = OperationId::new(identifier(tokens.next(), "operation")?)
        .map_err(|_| ControlError::InvalidValue("operation"))?;
    let instance = InstanceId::new(identifier(tokens.next(), "instance")?)
        .map_err(|_| ControlError::InvalidValue("instance"))?;
    let generation = GenerationId::new(identifier(tokens.next(), "generation")?)
        .map_err(|_| ControlError::InvalidValue("generation"))?;
    let vcpus = VcpuCount::new(number(tokens.next(), "vcpus")?)
        .map_err(|_| ControlError::InvalidValue("vcpus"))?;
    let memory = MemoryBytes::new(number(tokens.next(), "memory")?)
        .map_err(|_| ControlError::InvalidValue("memory"))?;
    let disk = DiskBytes::new(number(tokens.next(), "disk")?)
        .map_err(|_| ControlError::InvalidValue("disk"))?;
    let contract = ContractVersion::new(number(tokens.next(), "contract")?)
        .map_err(|_| ControlError::InvalidValue("contract"))?;
    let overlay = flag(tokens.next(), "declared overlay")?;
    let network = flag(tokens.next(), "declared network")?;
    let (hotplug, ephemeral_writeback, huge_pages) = decode_launch_tail(tokens)?;
    end(tokens)?;
    let mut machine = MachineSpec::new(vcpus, memory, disk).with_contract(contract);
    if let Some(hotplug) = hotplug {
        machine = machine.with_hotplug(hotplug);
    }
    let mut devices = DeclaredDevices::new(overlay, network);
    if let Some(capacity) = volume_capacity {
        devices = devices.with_volume_capacity(capacity);
    }
    Ok(Launch::new(
        operation,
        instance,
        Generation::new(generation, machine, devices),
    )
    .with_ephemeral_writeback(ephemeral_writeback)
    .with_huge_pages(huge_pages))
}

pub(in crate::control::request) fn decode_generation<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
    volume_capacity: Option<NonZeroU64>,
) -> Result<Generation, ControlError> {
    let generation = GenerationId::new(identifier(tokens.next(), "generation")?)
        .map_err(|_| ControlError::InvalidValue("generation"))?;
    let vcpus = VcpuCount::new(number(tokens.next(), "vcpus")?)
        .map_err(|_| ControlError::InvalidValue("vcpus"))?;
    let memory = MemoryBytes::new(number(tokens.next(), "memory")?)
        .map_err(|_| ControlError::InvalidValue("memory"))?;
    let disk = DiskBytes::new(number(tokens.next(), "disk")?)
        .map_err(|_| ControlError::InvalidValue("disk"))?;
    let contract = ContractVersion::new(number(tokens.next(), "contract")?)
        .map_err(|_| ControlError::InvalidValue("contract"))?;
    let overlay = flag(tokens.next(), "declared overlay")?;
    let network = flag(tokens.next(), "declared network")?;
    let hotplug = tokens
        .next()
        .map(|token| {
            HotplugBytes::new(number(Some(token), "hotplug")?)
                .map_err(|_| ControlError::InvalidValue("hotplug"))
        })
        .transpose()?;
    end(tokens)?;
    let mut machine = MachineSpec::new(vcpus, memory, disk).with_contract(contract);
    if let Some(hotplug) = hotplug {
        machine = machine.with_hotplug(hotplug);
    }
    let mut devices = DeclaredDevices::new(overlay, network);
    if let Some(capacity) = volume_capacity {
        devices = devices.with_volume_capacity(capacity);
    }
    Ok(Generation::new(generation, machine, devices))
}

fn decode_launch_tail<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<(Option<HotplugBytes>, bool, bool), ControlError> {
    let Some(token) = tokens.next() else {
        return Ok((None, false, false));
    };
    if let Some(bits) = token.strip_prefix("tuning=") {
        let (wb, hp) = tuning(bits)?;
        return Ok((None, wb, hp));
    }
    let hotplug = HotplugBytes::new(number(Some(token), "hotplug")?)
        .map_err(|_| ControlError::InvalidValue("hotplug"))?;
    let (wb, hp) = match tokens.next() {
        Some(next) => tuning(
            next.strip_prefix("tuning=")
                .ok_or(ControlError::TrailingField)?,
        )?,
        None => (false, false),
    };
    Ok((Some(hotplug), wb, hp))
}

/// Decodes a declaration flag, which is written as a digit so the packet stays one line of
/// unambiguous ASCII fields.
fn flag(token: Option<&str>, field: &'static str) -> Result<bool, ControlError> {
    match number::<u8>(token, field)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(ControlError::InvalidValue(field)),
    }
}
