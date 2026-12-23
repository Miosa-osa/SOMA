use soma::InstanceId;

use super::command::{CONTROL_TIMEOUT, command};
use super::container::{ContainerState, container_name, state};
use crate::{CpuResize, DimensionState, MemoryResize, ResizeFailure, ResizeOutcome, ResizeRequest};

const NANO_CPUS_PER_CPU: u64 = 1_000_000_000;
const BYTES_PER_MB: u64 = 1_048_576;

/// Why no dimension changes: a container keeps the limits it was created with.
const REASON: &str = "docker_backend_cannot_resize";

/// Reports the limits a sandbox's container has, and refuses to change either.
pub(crate) fn resize_container(
    instance: &InstanceId,
    request: ResizeRequest,
) -> Result<ResizeOutcome, ResizeFailure> {
    let name = container_name(instance);
    match state(&name) {
        ContainerState::Running | ContainerState::Paused => {}
        ContainerState::Stopped | ContainerState::Absent => return Err(ResizeFailure::NotFound),
        ContainerState::Changing | ContainerState::Unreachable => {
            return Err(ResizeFailure::Unavailable);
        }
    }
    let limits = command(
        &[
            "inspect",
            "--format",
            "{{.HostConfig.NanoCpus}} {{.HostConfig.Memory}}",
            &name,
        ],
        CONTROL_TIMEOUT,
    );
    let (cpus, memory_mb) = limits
        .succeeded()
        .then(|| parse(&limits.stdout.bytes))
        .flatten()
        .ok_or(ResizeFailure::Unavailable)?;
    Ok(ResizeOutcome {
        // The container's processes belong to the daemon, which may be in another machine.
        host_pid: 0,
        cpu: CpuResize {
            state: refused(request.cpu_count.is_none_or(|wanted| wanted == cpus)),
            requested: request.cpu_count,
            applied: cpus,
            booted: cpus,
            reason: Some(REASON.to_owned()),
        },
        memory: MemoryResize {
            state: refused(request.memory_mb.is_none_or(|wanted| wanted == memory_mb)),
            requested_mb: request.memory_mb,
            plugged_mb: 0,
            total_mb: memory_mb,
            booted_mb: memory_mb,
            ceiling_mb: memory_mb,
            reason: Some(REASON.to_owned()),
        },
    })
}

const fn refused(already_so: bool) -> DimensionState {
    if already_so {
        DimensionState::Unchanged
    } else {
        DimensionState::Unsupported
    }
}

fn parse(limits: &[u8]) -> Option<(u16, u64)> {
    let (nano_cpus, bytes) = std::str::from_utf8(limits).ok()?.trim().split_once(' ')?;
    let cpus = nano_cpus.parse::<u64>().ok()? / NANO_CPUS_PER_CPU;
    Some((
        u16::try_from(cpus).ok()?,
        bytes.parse::<u64>().ok()? / BYTES_PER_MB,
    ))
}
