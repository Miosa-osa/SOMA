# 0104 - A kept destroy is finished by its own repeat, and a destroy finishes retired checkpoints

Status: Proposed

## Context

[ADR 0093](0093-recorded-launch-shape-and-honest-checkpoint-lifecycle.md) lets `DELETE /v1/sandboxes/{instance}` discard a sandbox's checkpoints before destroying it, and promises that `destroyed` with an empty `retained_checkpoints` is only said of a sandbox that left nothing.
A review found two cases where that did not hold.

The first is the flow ADR 0093 itself invites.
A destroy without `discard_checkpoints` of a sandbox that has a checkpoint is carried out as a stop, and the stop is recorded under the destroy's own `operation_id`.
The caller reads `retained_checkpoints` and repeats the request with the same `operation_id` and `discard_checkpoints` true.
The checkpoints were discarded, and the engine then refused the destroy with `ManagedStateError::OperationConflict`, which the route answers as `409 state_conflict`, because that identity already named a stop.
Every repeat was refused the same way, and the checkpoints were already gone.

The second is an interrupted discard.
A discard renames the publication to `.discarded-<instance>.<checkpoint>` and then removes its files.
A removal that failed, or a process that died between the two, left the memory image and overlay in a directory that no listing reads.
The next destroy listed nothing, destroyed the sandbox, and answered an empty `retained_checkpoints` while the files were still on the host, with no identity left to discard them by.

## Decision

Both changes keep every request and response that was valid before.

### A destroy may finish the stop recorded under its own identity

`Engine::destroy_machine` admits a destroy whose `operation_id` is the one a completed stop of the same Instance was recorded under.
It is recorded as the destroy of an Instance that had already ended: the backend is asked for nothing, and the record becomes a destroy that the same request replays.
Before this change the engine answered `OperationConflict`.
The admission is narrow: the recorded operation is a stop, its status is stopped, and its cleanup is complete.
A stop that repeats the identity of a destroy still conflicts, and so does a destroy that repeats the identity of a suspension or of a command.

The same holds for a stop that did not complete.
A kept destroy that died part way left the record `Terminating` as a stop under the destroy's identity.
[ADR 0105](0105-bounded-termination-waits-and-launch-settlement.md) since records it as a destroy until its machine is released, so only records of earlier builds are in this state.
As first built, the destroy sent again met its own identity on that record and was refused with `OperationConflict` every time.
A forced destroy now adopts a record left `Terminating` as a stop or a suspension under its own `operation_id`: it records the termination again as a destroy, finishes the cleanup, and the same destroy then replays (`TerminationMode::may_finish` in `crates/soma/src/engine/managed_termination/mode.rs`).
Only a destroy adopts its own identity this way; a stop that reuses an identity still conflicts.
The adoption asks the backend to release the machine, so it is refused with `StateStoreFailureKind::Corrupt` to an engine of another backend kind than the one that launched the machine (ADR 0105).

The alternative was to make the host stop the sandbox under an identity derived from the destroy's.
It was not chosen because the receipt answered to the caller would then carry an identity the caller never sent, and records written before the change would still conflict.

The discards and the destroy are still not one transaction.
A destroy that is refused after the discards, for example by a store conflict or an incomplete cleanup, leaves the sandbox as it was and without its checkpoints.
The same request, with the same or a new `operation_id`, finishes it.

### A destroy finishes the retired checkpoints of its sandbox

`LocalRuntime::finish_checkpoint_discards` removes every `.discarded-<instance>.*` directory of one Instance.
The receipt inside each must still name that Instance and that checkpoint, and a directory with files and no receipt is a storage failure, as it is for a discard addressed by identity.
It holds the Instance's restore lease, like a discard.

The route uses it in two places.
With `discard_checkpoints` true it runs after the discards and before the destroy, and a failure refuses the request as `503 checkpoint_discard_unconfirmed`, which a caller already repeats.
After any destroy it runs before the checkpoints are listed for the answer, and `retained_checkpoints` is absent when it fails.
The member was already absent when the store could not be read, so a caller that treats an absent member as "not confirmed" needs no change.
The host also runs it after every destroy, without failing the destroy.
It no longer discards any published checkpoint there (ADR 0105).

`GET /v1/sandboxes/{instance}/checkpoints` is unchanged and does not show a retired checkpoint.
A retired checkpoint can no longer be restored or forked, so listing it as published would be untrue, and a read route that removes files was not wanted.

### A destroy that cannot list the checkpoints stops nothing

Whether a destroy is kept is decided from the listing of the sandbox's published checkpoints, which ADR 0105 since reads again once the machine is released.
As first built, a listing that failed was read as a sandbox with no checkpoints, and the kept destroy became a real destroy that left the images on the host with no record to discard them by.
`LocalRuntime::destroy_machine` now refuses with `ManagedFailure::StateStore(StateStoreFailureKind::Unavailable)` before anything is stopped or destroyed, which the route answers as a retryable `500 state_store_failure`.
The listing reads only the entries filed under the sandbox, so a foreign entry in the checkpoint root no longer fails it; an entry filed under the sandbox that cannot be read still does.
ADR 0093 states the same refusal for the route.

## Consequences

- The API version does not change: no field, status or code is added.
- An engine caller that sends a stop and then a destroy with one `operation_id` is no longer told about the reuse; the Instance is destroyed, which is what the second request asked for.
- A caller of the route may repeat a destroy with the same `operation_id` after adding `discard_checkpoints`.
- A destroy can now answer `503 checkpoint_discard_unconfirmed` for a checkpoint whose discard began in an earlier request.
- A destroy of a sandbox whose checkpoint store cannot be listed is refused until the store can be read, where it used to destroy the sandbox.
- A retired checkpoint whose removal keeps failing is reported on every destroy by an absent `retained_checkpoints`, and stays on the host until the storage fault is repaired.

## Evidence

`a_destroy_recorded_as_a_stop_is_finished_by_its_own_repeat` drives the engine's public interface with an in-memory store and a test backend, and failed with `OperationConflict` before the change.
`a_destroy_finishes_the_discards_of_its_instance_that_stopped_part_way` reads a temporary directory laid out as the checkpoint root.
`a_destroy_never_says_nothing_was_kept_while_a_discarded_checkpoint_is_still_on_the_host` drives the route through the HTTP parser and router against a route double.
`a_destroy_finishes_a_stop_left_unfinished_under_its_own_identity` in `crates/soma/tests/durable_lifecycle/launching.rs` drives the adoption with an in-memory store and a test backend.
`a_destroy_is_told_of_its_checkpoints_past_foreign_entries_and_never_told_none_on_a_failure` drives the listing a destroy decides by, over a temporary directory.
The line of `destroy_machine` that passes the failure on is not under a test, because a `LocalRuntime` with hosted machines cannot be opened without KVM.
Nothing was run on KVM: no real checkpoint was retired, and no destroy followed a real kept destroy.
