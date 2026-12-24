# 0101 - The eco CPU tier is part of the launch request

Status: Proposed

## Context

[ADR 0080](0080-eco-cpu-tier-cgroup-weight.md) added the `eco` CPU tier, and [ADR 0092](0092-eco-cpu-tier.md) the `result.cpu_tier` member of a create answer.
The engine recognises a repeated launch by its operation identity and a fingerprint of the request.
The fingerprint covered the workload, the Instance, the name, the shape and windowed egress, and not the tier.

A create repeated under one operation identity with the tier added or removed therefore matched the first launch.
It was answered `201` with the word the repeat named, while the running machine kept the tier of the first launch.
A control plane that first created a sandbox without the tier and then retried with `eco`, or the reverse, was told a tier the machine did not have.

## Decision

`eco` is part of the launch fingerprint.
It is added to the digest only when set, as windowed egress is, so the fingerprint of every launch that does not name `eco` is unchanged.

A launch repeated under its operation identity with `eco` added or removed is a different request.
The engine refuses it with `MachineAlreadyExists` while the first machine runs, which `soma-api` answers as `409 state_conflict`.
An exact repeat is still answered with the first launch's receipt.

`dedicated` is not added.
Launches recorded by earlier releases carry no tier in their fingerprint, and a stopped workspace restarts only when its start request matches the fingerprint it first launched with.
Adding `dedicated` would refuse the restart of every dedicated workspace created before the change.

## Compatibility

A build at API 1.16 or before this decision admitted `eco` and recorded the launch without it, and such a record is not told from that of a shared launch.
An exact repeat of an `eco` create that such a build recorded is refused once with `409 state_conflict` after an upgrade, and the machine goes on running.
A stopped workspace that such a build launched as `eco` is refused a start that names `eco`, and starts when the start names no tier, at the shared weight.
Taking the older record for an `eco` one would answer a repeat with a tier the machine may not have, so it is refused.
After a rollback the older build refuses a start of a workspace this build launched as `eco`.
No other record is affected.
The refusal uses a status and a code that a repeated create could already receive.

## Consequences

- A workspace launched as `eco` restarts only when its start request names `eco`, and a workspace launched without it does not restart as `eco`.
  Both are refused with `409 state_conflict`, read from the admission code and not exercised by a test.
  A workspace therefore keeps its eco tier, or its lack of one, for as long as its record lives.
- A repeat that changes between `shared` and `dedicated` is still answered as the first launch, with the word the repeat named.
- A restore and a fork name no tier, so their fingerprints are unchanged and they launch as shared.
- `result.cpu_tier` still states the tier the launch was admitted with, not a weight read from a cgroup.

## Evidence

`a_replay_that_changes_the_eco_tier_is_refused_in_both_directions` in `crates/soma/tests/cpu_tier_replay.rs` pins the refusal through the engine.
`an_eco_launch_is_a_different_request_and_the_other_tiers_are_unchanged` in `crates/soma/src/fingerprint/network_tests.rs` pins the digest.
No machine was launched on KVM.
