# 0090 - Keep-alive, required preparation and a prewarm revision

Status: Proposed

## Context

Three gaps in the loopback API made a control plane guess, and each guess could lose a machine or a setting.

A machine host ends a machine nobody has addressed for 30 minutes, so that a client that died between create and destroy does not leak one.
A control plane that runs always-on machines sent `keep_alive` on create, and every build refused the field as unknown.
The caller then created the machine without it and kept it alive by reading it every ten minutes, so a control-plane outage longer than the ceiling ended machines whose records still said running.

A create is served by a prepared machine when the host has one for the shape, and restores a machine on demand when it has none.
A caller that accepts only a prepared machine learned which it got from the receipt of a `201`.
It then failed the sandbox on its own side while the machine it had rejected stayed on the host with no owner.

`PUT /v1/prewarm` replaces the whole desired set, and a writer builds its replacement from an earlier `GET /v1/prewarm`.
Two writers that read the same set each wrote it back with their own change, and the second silently removed what the first had added.
Each saw its own readback, so neither could tell.

## Decision

`POST /v1/sandboxes` accepts two optional booleans, both `false` when absent.

`keep_alive` asks the host not to end the machine for idleness.
The machine host starts no idle watch for it, and a shutdown request on its socket is answered by carrying on.
The machine ends when its caller stops or destroys it, when its guest ends, or when the host process dies.
Any identified caller may set it, as any identified caller may create a sandbox: the machine still counts against capacity, and its record is still listed, stopped and destroyed like any other.
A caller that sets it owns the machine until it ends it, so it must keep the identity it created.
The field covers the machine that create starts and is not recorded; ADR 0102 says what a restore, a fork and a resume do.

`require_prepared` refuses the create, before a machine is built, unless a prepared machine serves it.
The refusal is `409 prepared_pool_short` with `retryable` true, carried by the new backend failure kind `PreparedPoolShort`.
The host admits the launch only by taking a machine primed for exactly its Generation and boot memory, and never an unprimed spare.
A launch that restores its own machine is refused too: a restore, a resume, a launch with transparent hugepages, and a launch with a volume on a host with no jail.
[ADR 0102](0102-required-preparation-refusals-and-keep-alive-on-relaunch.md) gives that refusal, which no refill clears, its own kind and code.
A machine host that was primed and still answered with an on-demand machine is ended before the create answers.
A `201` to a create that set the field therefore always carries the receipt preparation `prepared_worker`.
A refusal by a pool that was asked is counted as a miss in the prewarm readback, so a planner sees the demand.
The Docker and macOS backends keep no prepared machines and always refuse it, with the kind of ADR 0102.

`GET /v1/prewarm` and the answer to `PUT /v1/prewarm` carry `revision`, a string that names the desired set.
`PUT /v1/prewarm` accepts an optional `if_revision`.
When it is present the set is replaced only while it is still at that revision, and otherwise the answer is `409 revision_mismatch` with `result.revision` holding the current one and nothing changed.
The comparison and the replacement happen under one lock.
A request without `if_revision` replaces the set whatever it is, as before.

The revision is the first 128 bits of a SHA-256 over the set a caller controls: each target's reference, Generation, boot memory and count in a canonical order, the number of unprimed spares, and whether the set was persisted.
It is a digest and not a counter, so the persisted file keeps its format, the revision means the same after a restart, and a set changed and changed back is the set that was read.
What is built or claimed is not covered, so the revision holds still while the pool fills and drains.
A caller treats it as opaque.

## Compatibility

All of it is additive under the rule in `docs/product/reference/api-surface.md`: two optional request fields on create, one optional request field and one response field on prewarm, and two new error codes that only a request carrying a new field can receive.
The fields arrive with API minor 1.16, and a caller that needs one names `1.16` in `soma-api-version`, so an older host refuses with `400 api_version_unsupported` instead of an unknown-field `400`.

`soma::LaunchMachineRequest` and `soma::LaunchRequest` gain `with_keep_alive` and `with_require_prepared`, and `soma::BackendFailureKind` gains `PreparedPoolShort`.
The enum is exhaustive, so a backend or surface outside this repository that matches on it must add the arm.
`soma_local::PrewarmStatus` gains `revision`, `soma_local::PrewarmError` gains `RevisionMismatch`, and `soma_local::set_prewarm_targets_if` is new beside `set_prewarm_targets`.

The launch frame between `soma-api` and a machine host carries `keep_alive` only when it is set.
A machine host built before this decision refuses a frame that carries it, so a machine asked to stay is never held by a host that would reap it.

## Trust

`keep_alive` removes a reaper, so a caller that sets it and forgets the machine leaks it until someone destroys it.
The listener is loopback and reached through a trusted caller, which is the party that already decides which machines exist.
Capacity admission is unchanged, so a leaked machine is visible in `GET /v1/capacity` and `GET /v1/sandboxes`.

## Not decided here

The guest agent ends a session that receives no authenticated request for 24 hours, and that ceiling is compiled into every captured Generation.
`keep_alive` does not change it, so a kept machine still needs one guest request a day, which any command provides.
An inspection is answered by the machine host and does not reach the guest.
What the guest does when that ceiling passes was not established for this decision.
Removing it needs a guest protocol decision and a KVM run.

None of this was exercised on a KVM host.
The tests cover the request path, the pool claim, the idle decision, the wire frame, the revision and the refusal mapping, on a host without `/dev/kvm`.
