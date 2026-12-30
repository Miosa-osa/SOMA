//! Parsing launch, prepare, claim, recover, and fork payload fields, including hotplug and tuning.

use std::num::NonZeroU64;

use crate::{
    ContractVersion, DeclaredDevices, DiskBytes, Generation, GenerationId, HotplugBytes,
    InstanceId, Launch, MachineSpec, MemoryBytes, OperationId, VcpuCount,
};

use super::super::super::{
    ControlError,
    field::{end, extra_volumes, identifier, number, tuning},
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
    let tail = decode_launch_tail(tokens)?;
    end(tokens)?;
    if tail.extra_volumes > 0 && volume_capacity.is_none() {
        return Err(ControlError::InvalidValue("extra volumes"));
    }
    let mut machine = MachineSpec::new(vcpus, memory, disk).with_contract(contract);
    if let Some(hotplug) = tail.hotplug {
        machine = machine.with_hotplug(hotplug);
    }
    let mut devices = DeclaredDevices::new(overlay, network);
    if let Some(capacity) = volume_capacity {
        devices = devices.with_volume_capacity(capacity);
    }
    if tail.extra_volumes > 0 {
        devices = devices.with_extra_volumes(tail.extra_volumes);
    }
    Ok(Launch::new(
        operation,
        instance,
        Generation::new(generation, machine, devices),
    )
    .with_ephemeral_writeback(tail.ephemeral_writeback)
    .with_huge_pages(tail.huge_pages))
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
    let (hotplug, extra_volume_count) = decode_generation_tail(tokens)?;
    end(tokens)?;
    if extra_volume_count > 0 && volume_capacity.is_none() {
        return Err(ControlError::InvalidValue("extra volumes"));
    }
    let mut machine = MachineSpec::new(vcpus, memory, disk).with_contract(contract);
    if let Some(hotplug) = hotplug {
        machine = machine.with_hotplug(hotplug);
    }
    let mut devices = DeclaredDevices::new(overlay, network);
    if let Some(capacity) = volume_capacity {
        devices = devices.with_volume_capacity(capacity);
    }
    if extra_volume_count > 0 {
        devices = devices.with_extra_volumes(extra_volume_count);
    }
    Ok(Generation::new(generation, machine, devices))
}

fn decode_generation_tail<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<(Option<HotplugBytes>, u8), ControlError> {
    let Some(token) = tokens.next() else {
        return Ok((None, 0));
    };
    if let Some(count) = token.strip_prefix("extra_volumes=") {
        return Ok((None, extra_volumes(count)?));
    }
    let hotplug = HotplugBytes::new(number(Some(token), "hotplug")?)
        .map_err(|_| ControlError::InvalidValue("hotplug"))?;
    let extra = match tokens.next() {
        Some(next) => extra_volumes(
            next.strip_prefix("extra_volumes=")
                .ok_or(ControlError::TrailingField)?,
        )?,
        None => 0,
    };
    Ok((Some(hotplug), extra))
}

#[derive(Default)]
struct LaunchTail {
    hotplug: Option<HotplugBytes>,
    ephemeral_writeback: bool,
    huge_pages: bool,
    extra_volumes: u8,
}

fn decode_launch_tail<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<LaunchTail, ControlError> {
    let mut tail = LaunchTail::default();
    let Some(mut token) = tokens.next() else {
        return Ok(tail);
    };
    if !token.starts_with("tuning=") && !token.starts_with("extra_volumes=") {
        tail.hotplug = Some(
            HotplugBytes::new(number(Some(token), "hotplug")?)
                .map_err(|_| ControlError::InvalidValue("hotplug"))?,
        );
        let Some(next) = tokens.next() else {
            return Ok(tail);
        };
        token = next;
    }
    if let Some(bits) = token.strip_prefix("tuning=") {
        (tail.ephemeral_writeback, tail.huge_pages) = tuning(bits)?;
        let Some(next) = tokens.next() else {
            return Ok(tail);
        };
        token = next;
    }
    tail.extra_volumes = extra_volumes(
        token
            .strip_prefix("extra_volumes=")
            .ok_or(ControlError::TrailingField)?,
    )?;
    Ok(tail)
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
