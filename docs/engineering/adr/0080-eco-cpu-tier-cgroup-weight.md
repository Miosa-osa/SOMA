# 0080 - Eco CPU tier and cgroup v2 cpu.weight enforcement

Status: Accepted for implementation

## Context

SOMA previously accepted two `cpu_tier` values on `POST /v1/sandboxes` and runner creates: `shared` (default elastic bursting with proportional `cpu.weight = 100 * vcpus`) and `dedicated` (strict `cpu.max` equal to allocated vCPUs with proportional `cpu.weight`).
Idle-burst low-priority workloads need opportunistic burst access to idle host cores without competing equally against `shared` (`100` to `800`) or `dedicated` sandboxes when host CPU is contended.
Carrying only a `dedicated_cpu: bool` flag across `soma`, `soma-api`, and `soma-local` could not distinguish an `eco` tier from `shared`, and live CPU resize or prewarmed jail claim would otherwise rewrite cgroup `cpu.weight` back to `100 * vcpus`.

## Decision

1. Introduce a portable `soma::CpuTier` enum (`Shared`, `Dedicated`, `Eco`, defaulting to `Shared`) and carry it across `LaunchMachineRequest`, `LaunchRequest`, `LaunchConfig`, runner `CreateParams`, `LaunchTuning`, `Live`, and `LaunchWire`.
2. Accept `"eco"` alongside `"shared"` and `"dedicated"` in `CreateSandboxBody` (bumping `soma-api` to API `1.15`), runner `CreateParams`, and runner `LaunchConfig::validate`, rejecting unknown values with `"cpu_tier must be \"shared\", \"dedicated\", or \"eco\""`.
3. Serialize `LaunchWire::cpu_tier` only when non-default (`!CpuTier::is_shared`) so ordinary `shared` launches remain wire-compatible with older `machine-host` binaries while older hosts fail closed on `dedicated` or `eco` launches rather than running them under the wrong scheduling policy.
4. Define `soma_jail::CPU_WEIGHT_ECO = 50` and `CpuSharePlan::with_cpu_weight` so KVM burst planning (`resize::burst::plan`) keeps the host's configured burst mode for `CpuTier::Eco` (no `CpuBurstMode::Strict` cap) while pinning cgroup v2 `cpu.weight` to `50` across jailed launch, prewarmed jailed worker claim, unjailed initial fit, live resize, autosize, and guest-triggered reboot relaunch.

## Consequences

- `eco` sandboxes can burst onto idle host CPUs under the host's `SOMA_CPU_BURST` policy and physically yield CPU under Linux cgroup v2 EEVDF/CFS contention to `shared` (`100 * vcpus`) and `dedicated` sandboxes.
- Live resize and autosize of an `eco` sandbox never bump its cgroup `cpu.weight` above `50`.
- Claiming a prewarmed jailed worker (prepared as full-shape `Shared`) for an `eco` launch rewrites its cgroup CPU share before unpausing guest vCPUs, even when requested vCPUs match the Generation's booted vCPUs.
