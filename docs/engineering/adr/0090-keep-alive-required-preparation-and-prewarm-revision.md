# 0090 - Keep-alive, required preparation and a prewarm revision

Status: Proposed

## Context

[ADR 0079](0079-keep-alive-and-jailed-host-liveness.md) decides `keep_alive` on a create, which API 1.15 shipped, and that a host ends when its jailed worker dies.
This decision was made beside it on another branch and is reduced here to what it adds: what a shutdown request means to a kept machine, how a host is told of a dead worker, `require_prepared`, and the prewarm revision.

Three gaps in the loopback API made a control plane guess, and each guess could lose a machine or a setting.

A machine host ends a machine nobody has addressed for 30 minutes, so that a client that died between create and destroy does not leak one.
A control plane that runs always-on machines sent `keep_alive` on create, and every build before API 1.15 refused the field as unknown.
The caller then created the machine without it and kept it alive by reading it every ten minutes, so a control-plane outage longer than the ceiling ended machines whose records still said running.

A create is served by a prepared machine when the host has one for the shape, and restores a machine on demand when it has none.
A caller that accepts only a prepared machine learned which it got from the receipt of a `201`.
It then failed the sandbox on its own side while the machine it had rejected stayed on the host with no owner.

`PUT /v1/prewarm` replaces the whole desired set, and a writer builds its replacement from an earlier `GET /v1/prewarm`.
Two writers that read the same set each wrote it back with their own change, and the second silently removed what the first had added.
Each saw its own readback, so neither could tell.

## Decision

`POST /v1/sandboxes` accepts `require_prepared` beside the `keep_alive` of ADR 0079, both optional booleans that are `false` when absent.

`keep_alive` asks the host not to end the machine for idleness.
The machine host starts no idle watch for it, and a shutdown request on its socket is answered by carrying on.
The machine ends when its caller stops or destroys it, when its guest ends, or when its jailed worker or its host process dies.

ADR 0079 has the watcher of a jailed worker send the idle shutdown when the worker ends without its guest having ended it.
A shutdown request ends only a host that is idle by then, so on that message a host whose worker had crashed stayed, holding its socket name and reading as live, and one asked to stay never ended.
The watcher therefore sends a message of its own, `worker_ended`, and the loop answers it by releasing what is left and ending, whatever the machine was launched with.
The loop first reads from the worker itself that it ended, so a message that reaches the host of another machine under the same name ends nothing.
The message is sent only by a host to its own socket, and a host built before it refuses the line as a call it does not know.
An inspection that finds the machine gone ends the host too, and this host releases the machine first and gives up its name last.
It then closes the connection without an answer, which the caller reads as an unavailable machine, and the caller's next look finds no host.
A host whose network lease the broker did not confirm released keeps its name and stays to ask again (ADR 0096), so there the caller is told of a failure and not yet of a lost machine.

A guest that restarts itself ends its machine too, and its host starts the Instance again in place.
That start boots the Generation with a new root disk and never the checkpoint or the suspension the machine came from.
A jailed machine reaches it since its worker is watched until it ends; before that a restart inside a jail started nothing.
A machine launched by a restore, a fork or a resume is therefore not started again: it would answer as ready under the same identity without the disk it was given, and nobody would be told.
Neither is a machine whose workspace volume was detached while it ran ([ADR 0098](0098-volume-destroy-names-its-instance-and-launch-ownership-switch.md)).
The host releases such a machine and ends, and the sandbox reads as lost, whether or not it was asked to stay.
A durable volume keeps its data, and a new restore of the checkpoint or a create starts the sandbox again.
Whether a restart should bring back the disk the machine had is not decided.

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

All of it is additive under the rule in `docs/product/reference/api-surface.md`: one optional request field on create, one optional request field and one response field on prewarm, and two new error codes that only a request carrying a new field can receive.
They arrive with API minor 1.18, and a caller that needs one names `1.18` in `soma-api-version`, so an older host refuses with `400 api_version_unsupported` instead of an unknown-field `400`.

`soma::LaunchMachineRequest` and `soma::LaunchRequest` gain `with_require_prepared`, and `soma::BackendFailureKind` gains `PreparedPoolShort`.
The enum is exhaustive, so a backend or surface outside this repository that matches on it must add the arm.
`soma_local::PrewarmStatus` gains `revision`, `soma_local::PrewarmError` gains `RevisionMismatch`, and `soma_local::set_prewarm_targets_if` is new beside `set_prewarm_targets`.

The launch frame between `soma-api` and a machine host carries `keep_alive` only when it is set.
A machine host built before ADR 0079 refuses a frame that carries it, so a machine asked to stay is never held by a host that would reap it.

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
`a_host_ends_with_its_dead_worker` and `a_host_asked_to_stay_ends_with_its_dead_worker_too` in `crates/soma-local/src/backend/kvm/host/serve/worker_tests.rs` drive the serve loop and its watcher over a child process that lives and is then killed.
`only_a_machine_that_was_given_no_saved_disk_is_started_again` in the same file holds which machines a guest restart ends.
`a_refused_inspection_of_a_dead_machine_returns_once_its_host_cannot_be_found` in the same file holds the order in which an inspection ends one.
