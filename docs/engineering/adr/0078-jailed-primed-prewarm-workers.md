# 0078 - Jailed primed prewarm workers

Status: Accepted for implementation

## Context

ADR 0045 and ADR 0052 let a host prewarm identity-free restored microVMs per Generation and manage the desired set dynamically through `PUT /v1/prewarm`.
Those primed workers ran only on unjailed hosts because `KvmBackend::primed_machine_host` held an in-process `Session` and `targets.rs` refused primed targets whenever `Anchors::is_configured()` was true.
On production jailed hosts, every concurrent launch in a burst still paid full jail creation, namespace setup, KVM restore, and device construction on the request path.

## Decision

Primed prewarm workers run inside their own full sterile jail before entering the available pool, using a two-stage control protocol between the per-Instance `machine-host` broker and the jailed `soma-vmm` worker.

1. At prewarm time, `PrimedJailed::prepare` creates a full sterile jail (`user`, `mnt`, `pid`, `net`, `ipc`, and `uts` namespaces, empty read-only root, dedicated cgroup v2 leaf `soma-prewarm-<random>` under `SOMA_JAIL_CGROUP_ROOT`, and startup seccomp filter) containing strictly read-only descriptors: `/dev/kvm`, `RootDisk`, `MemorySnapshot`, `DeviceState`, and `Control`.
   Zero writable overlay, zero durable volume, zero TAP, zero activation socket, zero tenant secrets, and zero Instance identity enter the jail before claim.
2. The broker verifies the worker's `ProbeReport` containment attestation before sending `Request::Prepare(Generation)`.
   The worker restores the read-only Generation with paused vCPUs and replies `prepared`, entering `State::Prepared`.
   While parked, the worker refuses every tenant operation (`Execute`, `Pause`, `Resume`, `Stop`, `Launch`, or a second `Prepare`).
3. When a create claims a primed host, `PrimedJailed::claim` consumes the parked worker by value, clones a fresh unlinked private overlay head, opens any durable or scratch volume, updates the jail's cgroup v2 CPU limits for the requested shape, and transfers per-Instance descriptors (`OverlayHead`, `DataVolume`, `Tap`, `NetworkActivation`) over the control socket via `SCM_RIGHTS` with `Request::Claim`.
   The worker verifies every received descriptor via `fstat` (`soma_jail::verify_received_descriptor`), binds the Instance resources, unpauses the vCPUs, completes guest authentication and network activation, and replies `ready`.
4. Immediately after `ready`, the broker sends `Request::Seal` and requires `sealed`, narrowing the worker's seccomp filter from `Phase::Startup` to `Phase::SteadyState` before any tenant command can execute.
   A worker that refuses to seal or fails any claim step is destroyed and reconciled immediately and never returned to the pool.
5. `PUT /v1/prewarm` and `start_prewarm` accept primed targets on jailed hosts whenever jail anchors are usable and fail closed if jail anchors are misconfigured.
   Memory budget accounting, persistence, background refill, demand counters, and fallback to cold jailed launches when a burst exceeds the pool depth work identically to ADR 0052.
6. Retiring a surplus or rejected primed `machine-host` closes its handoff channel first and waits briefly for stdin EOF teardown before falling back to `SIGKILL`, so `Drop for PrimedJailed` reconciles the jailed worker, its cgroup v2 leaf, and its empty jail root cleanly.
   Live CPU and memory resize address the jail's owned `CgroupLeaf` directly rather than assuming the leaf is named after the `InstanceId`.

## Consequences

- Jailed production hosts keep attested, identity-free, paused microVMs prewarmed per Generation without relaxing namespace, empty-root, cgroup v2, descriptor-table, or steady-state seccomp isolation.
- Launches that exceed the primed pool depth, restore checkpoints, resume suspensions, or request transparent hugepages fall back cleanly to cold on-demand jailed launches and report `on_demand`.
- Shrinking targets, rejecting late builds, or shutting down `soma-api` closes the handoff pipe, on which each unclaimed host reconciles its own jail leaf and empty root.
- That is not proof against leaks, as this record first said.
  A host that is killed before it has reconciled, by the `SIGKILL` above or by anything else, leaves its `soma-prewarm-<random>` leaf and jail root, and so does one whose teardown fails.
  No Instance was assigned to them, so no record names them and nothing reclaims them ([ADR 0085](0085-jail-leaf-ownership-lock.md), [ADR 0098](0098-volume-destroy-names-its-instance-and-launch-ownership-switch.md)); an operator removes the directories.
