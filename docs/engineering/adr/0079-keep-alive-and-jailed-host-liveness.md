# 0079 - Keep-alive launches, jailed autosize PID reporting, and exited host liveness

Status: Accepted for implementation

## Context

Resident machine hosts (`machine-host`) run a 30-minute idle shutdown watcher so abandoned sandboxes do not leak forever.
Long-lived, always-on sandboxes can legitimately sit without host API calls for longer than 30 minutes while serving network traffic or waiting for a later user action, so an unconditional idle ceiling terminates live always-on machines.

Separately, on jailed hosts, the `machine-host` supervisor holds a lightweight control process while the jailed `soma-vmm` child owns guest RAM and vCPU threads.
Reporting `std::process::id()` as `host_pid` in `ResizeOutcome` caused the autosize controller to sample the supervisor's `/proc/<pid>/stat` and `VmRSS` instead of the jailed worker's, yielding zero usage and causing premature shrink to minimum resources.

Finally, three liveness gaps allowed dead hosted or jailed machines to report stale status or the wrong HTTP failure code:
1. `KvmBackend::host_kind` delegated `HostFailure::Absent` to `absent_kind`, which returned `BackendFailureKind::Unsupported` (`501 unsupported_backend`) whenever `hostd` still reported the instance live.
2. The jailed guest-end watcher returned immediately on its first `Worker::Running` poll instead of continuing to watch the jailed child, and did not tear down the host when the worker exited unexpectedly.
3. `inspect_resident` checked only the handle's `poisoned` bit rather than whether the jailed child process was still running, and `GET /v1/capacity` counted entries whose host was `absent` as running sandboxes.

## Decision

1. Add an opt-in boolean `keep_alive` (default `false`) to `POST /v1/sandboxes` (`CreateSandboxBody`, bumping `soma-api` to API `1.15`), `soma::LaunchMachineRequest`, `soma::LaunchRequest`, and `LaunchWire`.
   `LaunchWire::keep_alive` uses `#[serde(default, skip_serializing_if = "std::ops::Not::not")]` so ordinary launches (`keep_alive: false`) remain wire-compatible with older `machine-host` binaries, while older hosts fail closed on `keep_alive: true`.
   When `request.keep_alive` is `true`, `machine-host` does not spawn the 30-minute idle shutdown watcher; when `false`, the 30-minute idle ceiling remains unchanged.
2. Report the jailed `soma-vmm` worker's host-namespace PID (`jailed.pid()`) as `ResizeOutcome::host_pid` whenever a jailed worker holds the VM, falling back to `std::process::id()` for unjailed in-process sessions.
3. Treat `HostFailure::Absent` on the hosted path (`KvmBackend::host_kind`) as `BackendFailureKind::Unavailable` rather than `BackendFailureKind::Unsupported`.
   Keep the jailed guest-end watcher polling while the worker is running, send `Call::Shutdown` when the worker exits unexpectedly without a guest poweroff/reboot status, verify jailed worker liveness during `inspect_resident` (unlinking the socket before replying on a dead worker so `inspect_machine` immediately observes `SandboxLiveness::Absent` and answers `stopped` with `machine_lost`), and exclude `SandboxLiveness::Absent` entries from `GET /v1/capacity`'s `running_sandboxes` count.

Two details of point 3 were changed by [ADR 0090](0090-keep-alive-required-preparation-and-prewarm-revision.md).
The watcher sends `Call::WorkerEnded` instead of `Call::Shutdown`, because the serve loop answers a shutdown request by carrying on when the machine is kept or not idle.
An inspection that finds the worker dead releases the machine first, gives up the socket name last and then closes the connection without an answer, so the caller's next look finds no host.
A host whose network release is unconfirmed keeps its name while it asks again.
A worker whose machine ended after a failed operation now exits too, so its process stands for its machine.
An inspection of a jailed machine whose worker runs and gave no usable answer is refused and ends nothing.

A host that runs out of descriptors or memory while it accepts waits 50 milliseconds and accepts again.
Before, that one failure released a healthy machine.
`a_host_out_of_descriptors_keeps_its_machine` covers it over a test machine; nothing was run on KVM.

## Consequences

- Callers creating always-on sandboxes can pass `"keep_alive": true` on `POST /v1/sandboxes` (API `1.15`) to keep the `machine-host` alive across idle periods without altering the default 30-minute safety ceiling for ephemeral sandboxes.
- Autosize on jailed hosts samples the actual `soma-vmm` process holding guest CPU and RAM rather than the lightweight `machine-host` supervisor.
- What autosize asks of a machine host is not use of the sandbox and does not move the idle ceiling ([ADR 0111](0111-loopback-suspension-tenancy-volume-release-and-resize-answers.md)).
  As first built it was, so a range kept an abandoned sandbox alive.
- Dead hosted machines and dead jailed workers never report `ready`, never return `501 unsupported_backend` on absent sockets, and are not counted as running capacity.
