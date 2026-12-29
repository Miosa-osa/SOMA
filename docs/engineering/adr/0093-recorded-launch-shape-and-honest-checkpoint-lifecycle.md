# 0093 - Restore and fork read the recorded launch, and a destroy says what it kept

Status: Proposed

## Context

A control plane drives a sandbox's checkpoint lifecycle through the host-local `soma-api` routes.
Four defects were found where that contract made the caller guess or told it something untrue.

A restore and a fork are admitted only when the request restates the exact shape and name the source was launched with.
`POST /v1/sandboxes/{instance}/restore` and `POST /v1/sandboxes/{instance}/fork` required `shape`, and fork required `name`.
A caller that rebuilt the shape from its present configuration was answered `409 state_conflict` for every sandbox launched before that configuration changed.

`DELETE /v1/sandboxes/{instance}` stops a sandbox that has a published checkpoint and keeps its record and the checkpoint, and answered the state `destroyed` with nothing to say so.
A caller that recorded the sandbox as gone left the overlay and memory image on the host with no later way to reach them.

Every refused capture answered `409 checkpoint_refused`, whether the machine was paused, the guest kept memory plugged after boot, the declared volume was not attached, or a device was not quiescent.
A caller could not tell a refusal worth repeating from one that needs another action first.

A capture may take up to fifteen minutes, and a caller that stopped waiting had no way to learn what the host published without it.
A discard needs the checkpoint's `state_digest`, which only the lost answer carried.

## Decision

Three of the four changes are additions to API 1.x, and a request or response that was valid before is still valid.
The fourth, a capture refusal that names its cause, replaces the code of three existing conditions, so it is sent only to a request that states 1.18 or later, as its section records.
An earlier revision of this decision called all four additions and sent the new codes to every caller.

### Restore and fork take the shape and name from the record

`shape` is optional on restore and on fork, and `name` is optional on fork as it already was on restore.
A field left out is read from the source's durable record: `Engine::recorded_shape` returns the shape of the launch receipt, and `Engine::restore_owner` the name.
A field that is stated is held to the record exactly as before, so no admission rule is weaker.
A request that states no shape for a sandbox whose record holds none, which is the case for a checkpoint imported onto a replacement host, is answered `409 shape_not_recorded`.
One for a sandbox this host has no record of is answered `404 machine_not_found`, as the engine answers a request that states the shape, and so is a capture of a sandbox with no running machine.
Both answered `404 route_not_found` before, which reads as a service that lacks the route.
A fork that states no name from a source launched without one is answered `400 invalid_input`.

`image` stays required.
The record holds the resolved workload identity and not the reference that was resolved, so the engine cannot rebuild the request from the record alone.

The public runner's `POST /api/v1/sandboxes/{id}/fork` never required either field, and filled them in from its own configuration.
It now reads a shape left out from the same record, and uses its configured shape only where the record holds none.
An image left out is the one the runner launched the source from, which it knows only for a sandbox created, restored or forked since it started.
For any other source it uses its configured image, so a fork of a sandbox created with another `image` before a restart must state `image`, or is refused `409 state_conflict`.
An `image` stated to the runner's fork or restore is read as its create reads one, through the operator's `launch.image_generations`, so the name the sandbox was created with is the name to state.
A reference that a create would refuse is launched as it is written, and is held to the source's workload like any other.
A name the operator has mapped to another image since the create is read as the present map has it, and is refused `409 state_conflict`.
Before, both routes took a stated image unmapped, so stating the name the sandbox was created with was refused or did not resolve.
Before, a fork that left the shape or the image out was refused that way for every sandbox created with another `size` or `image`.

### A destroy reports the checkpoints it kept, and can be asked to discard them

The answer of `DELETE /v1/sandboxes/{instance}` gains `retained_checkpoints`, a list of `checkpoint_id` and `state_digest`.
A non-empty list means the host stopped the sandbox and kept its record and those checkpoints.
The member is absent only when the host could not read its checkpoint store after the destroy, or the service has no way to list checkpoints.
A host that cannot list the sandbox's checkpoints before the destroy refuses it as a state store that is unavailable, which a caller may send again, and stops nothing: a listing that failed is never read as a sandbox with no checkpoints.
An entry in the checkpoint root that is not filed under the sandbox does not fail its listing.
An entry filed under the sandbox that cannot be read still fails it, and so does any foreign entry for the listing of every sandbox's Generation holds that a prune of prepared Generations reads, which is not filtered by sandbox and refuses the prune.
A service whose facade cannot list checkpoints at all refuses the listing, and a destroy with `discard_checkpoints`, as `409 checkpoint_unsupported`: it cannot say there are none.
No facade in this repository is one: a host with no checkpoint store holds none and lists none.
An earlier revision answered an empty list and destroyed the sandbox.
`state` is still `destroyed`, because callers require that word today and changing it is the decision this record does not make.

The request gains `discard_checkpoints`, false when left out.
When it is true the handler discards every published checkpoint of the sandbox and then destroys it.
A discard that cannot be confirmed refuses the request before the destroy starts, so the answer `destroyed` with an empty list is only ever given for a sandbox that left nothing.
The discards and the destroy are not one transaction: a request that fails between them has removed some checkpoints and left the sandbox running, and repeating it finishes the work.
[ADR 0104](0104-a-kept-destroy-is-finished-by-its-repeat-and-by-its-retired-checkpoints.md) makes that true for a repeat that carries the `operation_id` of an earlier destroy that kept the checkpoints, and for a discard that was interrupted after it retired its publication.

### A capture refusal names its cause

`CheckpointFailure` gains `Paused`, `MemoryPlugged` and `VolumeNotAttached`, answered as `409 sandbox_paused`, `409 memory_plugged` and `409 volume_not_attached` to a request that states API 1.18 or later.
`409 checkpoint_refused` remains for a cause the host does not name.
The status is the one all four had, so a caller that reads only the status sees no change.
The three causes were answered `409 checkpoint_refused` before they had codes, so a new code for them is not an addition to a caller that matches on the old one.
On the loopback listener a request that states an earlier version, or none, is therefore still answered `409 checkpoint_refused` for all three, with the cause in the message, through the mechanism ADR 0091 describes for `operation_in_progress`.
An earlier revision of this decision sent the three codes to every caller.
A request to the public runner states no API version, so `POST /api/v1/sandboxes/{id}/checkpoints` answers `409 checkpoint_refused` for all four causes.
For the three named ones it carries the cause as `error.details.cause`, with the values `sandbox_paused`, `memory_plugged` and `volume_not_attached`, and in the message.
`details` is a member the runner's errors already had, so that is an addition; an earlier revision sent the three as codes on the runner too.
`a_refused_capture_keeps_its_code_and_names_its_cause_in_details` in `crates/soma-api/src/runner/service/checkpoint/route_tests.rs` covers it through `Runner::handle` against a fake host.

The enum is carried by name between the process that holds a machine and the process that asked.
A holder built before this change still answers `capture_refused`.
A client built before this change cannot read the new names and reports the capture as unconfirmed, which is retryable and therefore the safe misreading.

### A sandbox's published checkpoints can be listed

`GET /v1/sandboxes/{instance}/checkpoints` answers `instance_id` and `checkpoints`, each entry the receipt its capture answered.
It is scoped to the sandbox's tenant like every route that names a sandbox.
A receipt filed under a directory that names another sandbox or checkpoint fails the listing as `503 checkpoint_storage_unavailable` instead of being reported.

The owner records live under the state root, and a host that keeps that in memory loses them in a reboot while the checkpoints stay.
The tenant is therefore also kept on each published checkpoint directory, as the extended attribute `user.soma.tenant`.
It is written when a checkpoint is captured or imported, and by the record sweep for one an earlier build captured.
When a sandbox has no owner record, the list and the discard answer the tenant that every one of its checkpoints carries, and no other route does.
The runner's `DELETE /api/v1/checkpoints/{id}` reads it the same way when the host has no record of the sandbox.
A checkpoint that carries no tenant, such as one on a file system without extended attributes, is answered only to the platform after a reboot.
A build that does not know the attribute ignores it.

### A reset route is not added

A reset to a checkpoint is a stop followed by a restore, and a reset to the base Generation is a destroy with `discard_checkpoints` followed by a create that names the same `instance_id`.
Both sequences use routes that exist.
One route that does either atomically would need a new admission path in the engine and a proof on KVM that the overlay of the stopped machine is released, and it is left to its own decision.

## Consequences

- The API version is 1.18.
- A control plane no longer needs its own copy of the rule that derives a sandbox's name or shape.
- `ControlBody` no longer describes a destroy; `DestroyBody` does.
- A caller that keeps a snapshot must leave `discard_checkpoints` out and discard by id later, which it can do only while it still addresses the stopped sandbox.
- The destroy answer still says `destroyed` for a sandbox that was only stopped.
  The entry in `README-pending-decisions.md` narrows to that word.
- Nothing expires a kept checkpoint.
  A host fills unless the control plane discards what the listing shows.

## Evidence

`a_fork_takes_the_shape_and_image_its_source_was_launched_with` in `crates/soma-api/src/runner/service/fork_tests.rs` drives the runner's fork, before and after a restart, against a fake host.
`a_fork_and_a_restore_read_a_stated_image_as_the_create_did` beside it states a mapped name and exact references to both routes after a restart.
`a_stopped_instance_restores_with_the_shape_its_record_holds` drives the engine's public interface with an in-memory store and a test backend.
`tests/checkpoints.rs` in `soma-api` drives the four routes through the HTTP parser and router against a route double.
`a_listing_holds_each_published_receipt_and_refuses_one_filed_under_another_name` reads a temporary directory laid out as the checkpoint root.
`a_capture_refusal_is_named_as_the_callers_api_version_names_it` in `crates/soma-api/tests/checkpoints.rs` drives the capture route through `handle` for a request that states no version, one that states 1.17 and one that states 1.18, against a route double that refuses with each cause.
The unit test in `crates/soma-api/src/handler/checkpoint/refusal.rs` pins the status and code of each refusal on both sides of that gate.
Nothing was run on KVM: no capture was refused by a real paused machine, by plugged memory or by a detached volume, and no destroy discarded a real checkpoint.
