# 0102 - Required preparation refusals, replayed launch options and keep-alive on a relaunch

Status: Proposed

## Context

[ADR 0079](0079-keep-alive-and-jailed-host-liveness.md) added `keep_alive` to a create, and [ADR 0090](0090-keep-alive-required-preparation-and-prewarm-revision.md) added `require_prepared`.
A review of that work found four places where what it promised did not hold.

A create refused with `409 prepared_pool_short` was said to leave the `instance_id` free to be created again.
The engine kept a terminal record of the refused launch, and an exact repeat of its operation was answered `409 replay_unavailable` with `retryable` false.
The launch fingerprint does not cover `require_prepared`, so the same operation sent again without the field, which is the natural fall back to an on-demand machine, met the same answer.
A control plane that chooses the `operation_id` of a create could therefore not retry on the same host after its pool refilled.

Every refusal of a required preparation was `prepared_pool_short` with `retryable` true.
The Docker and macOS backends keep no prepared machines, and the KVM backend always restores a launch with transparent hugepages, or with a volume on a host with no jail, on demand.
Those hosts refuse the request every time, with a message that says the pool refills, and a caller that reads `retryable` as leave to ask again never stops.

A `201` to a create that set `require_prepared` was said to always carry the receipt preparation `prepared_worker`.
Neither field is part of the launch fingerprint, so a create that repeated the operation of a running on-demand machine and now set `require_prepared` or `keep_alive` was answered with the stored receipt and a `201`.
The backend was not asked, so the on-demand machine was handed back and the running host kept its idle watch.

`keep_alive` reached only the machine a create started.
An in-place restore, a fork and a resume from a suspension each start a new machine host, and built its launch with the field unset, so an always-on sandbox was again ended after 30 idle minutes.
Nothing in the reference said so.

## Decision

### A refusal for want of a prepared machine leaves no record

When a launch is refused with `PreparedPoolShort` or `PreparedNotOffered`, nothing was built.
The engine releases the launching record it wrote for the launch instead of replacing it with a terminal one, once the rollback is confirmed complete.
The identity then reads as absent, so the same operation is admitted again, with the requirement or without it, and a different operation is admitted as before.
A launch that took the place of the record of an ended or lost machine puts that record back instead, because it can be all that names the checkpoints of the Instance ([ADR 0055](0055-release-terminal-machine-records.md)); both kinds of operation are admitted there just the same.
As first built that record was released too, and its owner was forgotten while the checkpoints stayed on the host.
A launch that was admitted over an earlier attempt of the same operation is the exception: its record stays launching, because released it would read as a launch that never began while the earlier attempt may have run (ADR 0105).
The same operation is admitted again there too, and a different operation is refused until the record is destroyed.
A start of a stopped sandbox that is refused the same way puts the stopped record back, as every failed start does.

### A host that never serves the request from a pool says so

`soma::BackendFailureKind` gains `PreparedNotOffered`.
A backend answers it when the launch required a prepared machine and the backend builds that request on demand whatever its pool holds.
`soma-api` answers it as `422 prepared_not_offered` with `retryable` false.
`PreparedPoolShort` and `409 prepared_pool_short` keep their meaning and stay retryable: a pool was asked and had no machine for the shape.
A machine host that was primed and still answered with an on-demand machine is ended and reported as `PreparedPoolShort`, because another claim may be served.
Only the pool refusal is counted as `claimed_miss`, because the other is not demand a planner can meet by priming.

`PreparedNotOffered` is not final for the request, only for the host: a host with a jail serves a volume launch from its pool, and a create without the requirement is served on demand.

### A repeated launch is never answered with options it did not run with

A launch that sets `keep_alive` takes the fingerprint `kept_alive(launch)`, derived from the fingerprint it would otherwise have.
A launch that does not set it keeps the fingerprint it always had, so no recorded fingerprint changes.
A repeat of a running launch with the field added or removed is then a different request, and is refused as an existing machine is, with `409 state_conflict`.

The field is not part of what a stopped sandbox was allocated as.
A sandbox with a volume starts again, and an imported checkpoint is restored, when its recorded fingerprint names the launch either with or without the field, so a caller may change the field at a start.
This is where it differs from the eco tier of [ADR 0101](0101-eco-tier-is-part-of-the-launch-request.md), which a start must restate.

`require_prepared` does not join the fingerprint, because it does not describe the machine and a caller must be able to drop it under the same operation.
Instead a replay that sets it is answered only when the stored receipt says `prepared_worker`, and is otherwise refused with `ManagedStateError::OperationConflict`, which is `409 state_conflict`.
The running machine is left as it is.

### A restore, a fork and a resume accept `keep_alive`

`POST /v1/sandboxes/{instance}/restore`, `POST /v1/sandboxes/{instance}/fork` and `POST /v1/suspensions/{suspension}/resume` accept an optional boolean `keep_alive`, `false` when absent.
It is carried to the launch exactly as the field of a create is.
A request that leaves it out starts a machine under the 30 minute idle ceiling, whatever the create asked for, and the reference now says so.
The public runner ends sandboxes by its own lifetime rules and its create accepts no such field, so its restore route refuses the field with `400 invalid_input`.
The runner itself sets the option on every launch, restore and fork it makes, because the lifetime it answered a create with is the one that holds.
As first built it left the option unset, so a machine that was promised a longer life, or one without an end, was ended after 30 idle minutes while its record stayed ready.
A machine the runner launched before that change keeps the ceiling until it ends.
An exact repeat of a restore or fork operation that an earlier build answered is refused once with `409 state_conflict`, as a repeated create is below.

The field is not recorded with the launch.
The durable record refuses unknown fields, so a record that held it could not be read by the build before it, and whether launch options belong in the record is the decision already open for the CPU tier.
A caller that keeps a sandbox alive therefore states the field on every request that starts its machine.

## Compatibility

Three optional request fields, one new error code and one new failure kind, all within API minor 1.18, which no release has shipped.
The three request fields are the `keep_alive` of a restore, a fork and a resume; the one on a create is that of API 1.15.
The new code is answered only to a create that sets `require_prepared`, and only where the earlier build answered `409 prepared_pool_short` for a request it would never serve.
A caller that matches on that earlier code and status to retry elsewhere no longer retries these, which is the correction.

`soma::BackendFailureKind` is exhaustive, so a backend or surface outside this repository that matches on it must add the arm.
`soma_local::ResumeRequest` gains the public field `keep_alive`, so code that builds one by naming its fields must name it.
The refusal a machine host can name gains `prepared_not_offered`; no host sends it, because the requirement is decided in the process that admits the launch.

A sandbox created with `keep_alive` by a build at API 1.15 or 1.16 has a plain fingerprint, so its exact repeat that states the field is refused once with `409 state_conflict` after an upgrade, and the machine goes on running.
A stopped one starts either way, because a start is matched with or without the field.
A build before this decision refuses the start of a stopped sandbox that this build launched with `keep_alive`, because it knows only the plain fingerprint.

## Trust

Nothing here widens what a caller may do.
`keep_alive` on a restore, a fork or a resume is the permission a create already gives the same caller, and the runner's refusal keeps it away from runner keys.
Releasing the record of a refused launch removes only a record whose rollback is confirmed, by the revision that was written, so a record that moved is kept.

## Not decided here

Whether `keep_alive` should be recorded with the launch, so that a restore reapplies it without being told, is left with the same question for the CPU tier in `README-pending-decisions.md`.

## Evidence

`a_launch_that_requires_a_prepared_machine_is_not_served_on_demand`, `a_repeated_launch_is_not_answered_with_options_the_machine_was_not_launched_with` and `a_kept_launch_replays_only_as_a_kept_launch` drive the engine's public interface with an in-memory store and a test backend.
`a_restore_asked_to_keep_the_machine_alive_launches_it_kept` drives the restore route through the HTTP parser and router against a route double.
`a_resume_asked_to_stay_launches_a_machine_that_is_kept` reads the launch a resume builds from a sealed Suspension in a temporary directory.
`a_short_prepared_pool_has_its_own_retryable_conflict` pins the status, code and `retryable` of both refusals.
`only_a_machine_not_asked_to_stay_ends_at_the_idle_ceiling` and `a_machine_asked_to_stay_is_given_no_idle_watch` pin the idle decision and that no watch is started, without depending on how long the host has been up.

Not tested: a stopped sandbox with a volume starting again with the field changed, because the engine's test backend has no workspace launch.
Nothing was run on KVM: no primed machine was claimed, no machine host was left without its idle watch for 30 minutes, and no restore, fork or resume started a kept machine on a real host.
The `PreparedNotOffered` arms of the KVM, Docker and macOS backends were compiled and not run.
