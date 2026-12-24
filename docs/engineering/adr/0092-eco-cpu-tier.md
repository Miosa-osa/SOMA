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
  The Docker backend creates an eco container with `--cpu-shares 512`, half of Docker's default, which is half the share of any other container whatever its CPU count and is not the per-vCPU weight a jailed machine gets.
  In each of these cases the create still answers `eco`, as it answers for `dedicated`, and the machine runs at the weight it had.
  Stating the applied weight needs a fact carried back from the machine host, which is listed in `README-pending-decisions.md`.
- A create replayed under its operation identity with `eco` added or removed is refused with `409 state_conflict`, by [ADR 0101](0101-eco-tier-is-part-of-the-launch-request.md).
  A replay that changes between `shared` and `dedicated` is still answered as the first launch, with the word the replay named.
- A restore, a fork and a resume from a suspension launch at the shared tier, because their request bodies carry no tier.
  This was already true of `dedicated` and is not changed here.
- The public runner's create does not accept `eco`.

## Evidence

`an_eco_plan_halves_the_weight_and_keeps_the_quota` in `crates/soma-jail/src/burst.rs` pins the plan.
`creating_an_eco_sandbox_asks_the_engine_for_the_eco_tier` in `crates/soma-api/tests/cpu_tier.rs` pins the wire: its stand-in for the host records the tier of every launch it is asked for, and the test asserts the engine was asked for eco only when the create named `eco`.
It replaces a test that asserted the word the request itself had sent.
`a_tier_this_service_does_not_know_launches_nothing` in the same file pins the refusal of an unknown word.
`an_eco_launch_crosses_with_its_tier_and_a_host_that_predates_it_refuses` in `crates/soma-local/src/backend/kvm/host/tests/tuning.rs` pins the launch message.
`each_tuning_option_reaches_the_host_by_itself_and_a_host_that_predates_it_refuses` in the same file sets each of the five tuning options alone and sends it through the functions the client and the host use to fill and read the message; the bytes of the message did not change with them.
`an_eco_launch_is_jailed_at_half_the_weight_with_the_shared_quota` in `crates/soma-local/src/backend/kvm/lifecycle/extras.rs` pins the plan both jailed launch paths take from the tier.
`an_eco_container_is_created_with_half_the_default_cpu_shares_and_no_other_is_changed` in `crates/soma-local/src/backend/docker/launch.rs` pins the arguments of the Docker create.
No machine was launched on KVM and no container was created, so the weight a kernel reports for an eco machine or container was not observed.
