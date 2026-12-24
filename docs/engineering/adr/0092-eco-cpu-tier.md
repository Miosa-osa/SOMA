# 0092 - An eco CPU tier with half the fair share

Status: Proposed

## Context

`POST /v1/sandboxes` accepts `cpu_tier` with the values `shared` and `dedicated` since API 1.13.
Every jailed machine gets a cgroup `cpu.weight` of 100 for each allocated vCPU, and a `cpu.max` the host's burst policy chooses.
`dedicated` replaces the burst policy with a strict cap at the allocation.

The MIOSA control plane sells a third tier, `eco`, at a lower price for work that may be slowed when the host is busy.
`soma-api` refused `cpu_tier` `eco` with `400 invalid_input`.
The control plane then removed the field and created the sandbox again, so an eco sandbox ran with the shared weight and nothing recorded the difference.

## Decision

`cpu_tier` accepts a third value, `eco`.
An eco machine keeps the `cpu.max` and `cpu.max.burst` a shared machine of the same allocation gets, and takes half the `cpu.weight`: 50 for each allocated vCPU, never below 1.
It therefore runs as fast as a shared machine on an idle host and gets half the share of one while the host is contended.

The tier travels as `LaunchMachineRequest::with_eco_cpu` and `LaunchRequest::with_eco_cpu` beside the existing dedicated flag.
`soma-jail` applies it with `CpuSharePlan::eco`, on the plan the burst policy produced.
The machine keeps the tier for its lifetime, so a live CPU resize plans the eco weight for the new allocation.

A create that names `cpu_tier` is answered with `result.cpu_tier`, the word it named.
A create that names none is answered as before, with no such member.
The member says that the service read the field and admitted the launch with that tier.
It is not a reading of the machine's cgroup, and the Consequences name where the two can differ.

A word outside the three is still refused with `400 invalid_input`.

## Compatibility

A new value of an existing field and a new response member are additions, so they arrive with the next API minor.
A service at an earlier minor refuses `eco` with `400 invalid_input` and never ignores it.
The launch message between `soma-api` and a machine host gains an `eco_cpu` member that is written only when true, so launches of the other tiers are byte-identical to before.

## Consequences

- The control plane can stop removing `cpu_tier` on a refusal.
  It can require `result.cpu_tier` to equal what it sent, which tells a service that read the field from one that never did.
- `result.cpu_tier` does not prove that a weight was written.
  The weight is enforced only where a jailed worker has a cgroup leaf with the CPU controller.
  A machine that is not jailed has its weight written only when a cgroup root is configured, and a failure to write it there is discarded.
  A prepared jailed worker with no cgroup handle has nothing written.
  The macOS development backend and a kernel without `cpu.weight` accept the tier and apply nothing.
  In each of these cases the create still answers `eco`, as it answers for `dedicated`, and the machine runs at the weight it had.
  Stating the applied weight needs a fact carried back from the machine host, which is listed in `README-pending-decisions.md`.
- A create replayed under its operation identity with `eco` added or removed is refused with `409 state_conflict`, by [ADR 0101](0101-eco-tier-is-part-of-the-launch-request.md).
  A replay that changes between `shared` and `dedicated` is still answered as the first launch, with the word the replay named.
- A restore, a fork and a resume from a suspension launch at the shared tier, because their request bodies carry no tier.
  This was already true of `dedicated` and is not changed here.
- The public runner's create does not accept `eco`.

## Evidence

`an_eco_plan_halves_the_weight_and_keeps_the_quota` in `crates/soma-jail/src/burst.rs` pins the plan.
`creating_an_eco_sandbox_launches_it_and_states_the_tier_back` in `crates/soma-api/tests/cpu_tier.rs` pins the wire.
`an_eco_launch_crosses_with_its_tier_and_a_host_that_predates_it_refuses` in `crates/soma-local/src/backend/kvm/host/tests/tuning.rs` pins the launch message.
`an_eco_launch_is_jailed_at_half_the_weight_with_the_shared_quota` in `crates/soma-local/src/backend/kvm/lifecycle/extras.rs` pins the plan both jailed launch paths take from the tier.
No machine was launched on KVM, so the weight a kernel reports for an eco machine was not observed.
