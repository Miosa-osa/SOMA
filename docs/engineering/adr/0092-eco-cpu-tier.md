# 0092 - A create states back the CPU tier it was admitted with

Status: Proposed

## Context

[ADR 0080](0080-eco-cpu-tier-cgroup-weight.md) decides the `eco` tier, its cgroup `cpu.weight` of 50 whatever the allocation, and its wire form, and API 1.16 shipped them.
This decision was made beside it on another branch, with a weight of 50 for each allocated vCPU and a flag of its own.
Those are dropped: `soma::CpuTier`, the `cpu_tier` member of the launch message and the weight of 50 are the only forms.
What is left here is what a create answers, and what the backends that are not KVM do with the tier.

Before the tier existed, `soma-api` refused `cpu_tier` `eco` with `400 invalid_input`.
The MIOSA control plane then removed the field and created the sandbox again, so an eco sandbox ran with the shared weight and nothing recorded the difference.
A service that accepts the word says nothing in its answer of having read it.

## Decision

A create that names `cpu_tier` is answered with `result.cpu_tier`, the word it named.
A create that names none is answered as before, with no such member.
The member says that the service read the field and admitted the launch with that tier.
It is not a reading of the machine's cgroup, and the Consequences name where the two can differ.

The Docker backend creates an eco container with `--cpu-shares 512`, half of Docker's default, which is half the share of any other container whatever its CPU count.
The macOS development backend accepts the tier and applies nothing.

## Compatibility

A new response member is an addition, and it arrives with API minor 1.18.
A service at 1.16 or 1.17 accepts `eco` and answers without the member, and one before 1.16 refuses the word with `400 invalid_input`.
The launch message is that of ADR 0080.
Its `cpu_tier` member replaced the `dedicated_cpu` of the builds before it, and each side refuses the member it does not know, so a `dedicated` or `eco` launch between builds is refused and never run at another tier.
An unreleased build of this branch wrote `eco_cpu`, which is refused the same way.

## Consequences

- The control plane can stop removing `cpu_tier` on a refusal.
  It can require `result.cpu_tier` to equal what it sent, which tells a service that read the field from one that never did.
- `result.cpu_tier` does not prove that a weight was written.
  The weight is enforced only where a jailed worker has a cgroup leaf with the CPU controller.
  A machine that is not jailed has its weight written only when a cgroup root is configured, and a failure to write it there is discarded.
  A prepared jailed worker with no cgroup handle has nothing written.
  The macOS development backend and a kernel without `cpu.weight` accept the tier and apply nothing.
  The weight of an eco container is not the one a jailed machine gets.
  In each of these cases the create still answers `eco`, as it answers for `dedicated`, and the machine runs at the weight it had.
  Stating the applied weight needs a fact carried back from the machine host, which is listed in `README-pending-decisions.md`.
- A create replayed under its operation identity with `eco` added or removed is refused with `409 state_conflict`, by [ADR 0101](0101-eco-tier-is-part-of-the-launch-request.md).
  A replay that changes between `shared` and `dedicated` is still answered as the first launch, with the word the replay named.
- A restore, a fork and a resume from a suspension launch at the shared tier, because their request bodies carry no tier.
  This was already true of `dedicated` and is not changed here.
- The public runner's create accepts `eco` (ADR 0080) and its answer does not state the tier.

## Evidence

`creating_a_sandbox_forwards_eco_shared_and_dedicated_cpu_tiers` in `crates/soma-api/tests/cpu_tier.rs` pins the answer beside the launch: its stand-in for the host records the tier it is asked for, because the word in the answer is the word of the request.
`each_tuning_option_reaches_the_host_by_itself_and_a_host_that_predates_it_refuses` in `crates/soma-local/src/backend/kvm/host/tests/tuning.rs` sets each tuning option alone and sends it through the functions the client and the host use to fill and read the message.
`an_eco_launch_is_jailed_at_the_eco_weight_with_the_shared_quota` in `crates/soma-local/src/backend/kvm/lifecycle/extras.rs` pins the plan both jailed launch paths take from the tier.
`an_eco_container_is_created_with_half_the_default_cpu_shares_and_no_other_is_changed` in `crates/soma-local/src/backend/docker/launch.rs` pins the arguments of the Docker create.
No machine was launched on KVM and no container was created, so the weight a kernel reports for an eco machine or container was not observed.
