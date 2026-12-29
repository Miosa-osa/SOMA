# 0058. Resident checkpoint state

Status: Accepted for implementation

## Context

Generation snapshots are produced before a guest receives an Instance identity.
A running sandbox checkpoint can contain tenant data, session state, and credentials in guest memory and in its writable disk.
A generation builder, cache, or restore path must never admit such a checkpoint as a template.

## Decision

Give resident checkpoint state its own magic, schema version, and source Instance identifier.
Reuse the bounded machine header and architecture section codec, and require the resident form to omit the Generation repair-point marker.
Keep the Generation encoder and decoder byte-compatible, including their requirement for the repair-point marker.
Capture the processor, interrupt controller, timer, and clock state from the same paused KVM view used by Generation capture.

The trusted host broker owns checkpoint authorization, staging, and publication.
The VMM may write data only to explicitly handed-off descriptors and must keep arbitrary host paths outside the jail.
A sealed worker receives the bounded request and its descriptors in the same Unix sequenced packet.
The steady-state filter admits the specific KVM state reads needed to take a checkpoint and reserves restore's state writes for startup.
The broker checks the worker's state digest against the staged manifest and publishes only after the worker confirms capture and resume.
Publish a checkpoint receipt only after the memory and disk objects and state manifest are durable and verified.
A capture of a running sandbox must resume that same sandbox before reporting success.
A failed capture must discard uncommitted objects and either resume the original sandbox or report a failure that reflects its actual state.

The SOMA API capture route is `POST /v1/sandboxes/{instance}/checkpoints`.
The caller supplies a canonical operation identity, and a repeat on the same live Instance returns its published receipt without recapturing.
The public runner checks tenant ownership before handing off the request, and the raw host listener is a trusted loopback interface.
A host with no configured private checkpoint directory, or a worker without descriptor capture support, refuses the operation.

Restore must validate the expected tenant, source Instance, Generation and artifact digests, and machine compatibility before mapping any checkpoint bytes.
An ordinary Generation restore may never read resident checkpoint state.
Same-instance recovery and fork have separate authority and identity requirements.
Restoring or forking may not duplicate host handles, guest control credentials, or network authority.

### Known limit: an instruction can be run a second time

A vCPU that left `KVM_RUN` for a port or MMIO access finishes that instruction only on its next entry.
A pause claimed between the two leaves the instruction unfinished in the captured registers.
The sandbox that was captured is not affected, because the same vCPU enters again.
A machine restored or forked from that state can run the instruction again, for example print one console byte twice.
This was read from the run loop in `crates/soma-kvm/src/x86_64/run.rs` and from KVM's interface, and was not observed.
One entry with `immediate_exit` set before the pause is claimed would close it, and it is not made because no test here could show it without KVM.

### Known limit: copies share random state until the guest is repaired

The captured kernel's random generator is part of the memory every copy starts from.
The agent refreshes it first thing after it notices the lost control connection, and it can only do that once the vCPUs run, so the captured processes run beside it until then.
Two copies of one checkpoint can draw the same values in that time, which was not measured.
Nothing in the guest can close this alone, because the captured processes are already runnable when the machine starts.
[ADR 0121](0121-hold-the-workload-around-a-checkpoint-and-write-its-files-on-request.md) closes it for a guest agent of API level 7: the processes are held before the capture and let go after the refresh.
It stays for a checkpoint of an older agent.

## Same-Instance restore

The broker supplies the expected Instance and Generation IDs, the published state digest, and private open artifacts.
The resident entry point checks compatibility and hashes the state, RAM, immutable root, and private writable head against the captured records before creating the VM.
ADR 0069 lets it skip the RAM, root, and head hashes when the broker attests their exact stamps.
It verifies that the private writable head is a different inode from the saved overlay.
The restored VM retains the Instance identity and starts without network authority.
The prepared VM is not an authenticated session or a Ready result.
A worker must publish fresh reconnect material and verify an authenticated command before reporting readiness.

The adjacently stored guest agent must support authenticated reconnect before the runtime can accept a restored Instance.
When its previous idle transport closes, the agent checks once for a new launch page that the broker installed before the vCPU ran.
The page must name the same Generation and Instance and a new operation.
The agent rotates entropy and corrects wall time, preserves the guest's files and process state, and authenticates a fresh session.
An absent page, an invalid binding, or any handshake failure ends the guest.
Protocol and authentication failures on the old channel never enter reconnect.

The VMM worker admits this path as a separate source and enters the same authenticated command loop used by ordinary sandboxes.
It refuses an Instance, Generation, or CID different from the authorized restore request and refuses a network attachment or new launch secrets on this path.

The sealed-worker control request names recovery explicitly and carries the broker's expected state digest.
The state, RAM, root, and new writable head use the existing attested descriptor slots.
When a writable head exists, the original overlay descriptor travels with the recovery request so the worker can reject aliasing independently.
The worker only accepts recovery as its first launch and must confirm the fresh command session before the broker seals it.

## Managed restore admission

A managed restore request names the existing Instance, a published checkpoint operation, and a distinct restore operation.
The engine admits it only from a confirmed stopped record for the same workload and machine shape.
The durable store's revision comparison grants a single restore owner before contacting the machine host.
The restored worker becomes addressable under the same Instance after the host confirms readiness.
A duplicate must never initiate another launch or clean up an in-progress restore.
The host launch handoff carries a checkpoint operation ID, never an artifact path.
The host must reject recovery if it cannot use an isolated sealed worker, and older hosts must reject the unfamiliar handoff rather than perform a fresh launch.
A restore skips ordinary post-launch warmup and begins without a claimed network, attached volume, or new launch secrets.
The trusted host listener exposes restore as `POST /v1/sandboxes/{instance}/restore` with the checkpoint ID, restore operation ID, and workload request.
The host compares the resolved Generation and workload request to the stopped record before opening the checkpoint.

## Retention

A published checkpoint keeps its stopped Instance record and its exact prepared Generation eligible for restore.
The terminal record sweep consults the checkpoint directory before releasing a stopped record, and prepared-Generation pruning includes each published checkpoint as a holder.
Both checks operate on atomically published directories and fail closed when checkpoint metadata cannot be read.
Files still being staged do not hold a terminal record or a Generation.
The stopped record of an Instance with a published checkpoint is also kept beside the checkpoints, so that a reboot that clears the state root leaves it restorable ([ADR 0120](0120-paused-sandboxes-outlive-a-reboot-and-capture-runs-in-the-jail.md)).

A capture is written into `.staging-` and 32 hexadecimal digits under the checkpoint root, and holds the sandbox's memory in the clear.
The capture holds an exclusive advisory lock on that directory until it ends, which the kernel releases when its process dies.
The next capture on the host, and every runtime that opens there, removes the ones nobody holds.
Creating one, and renaming an abandoned one, are both done under a lock on the checkpoint root.
The files are removed after that lock is let go, with the stage itself still held, so no other capture and no runtime that opens waits for them; the process that found the stage does.
As first built they were removed under the lock, and every capture and every opening runtime of the host waited until large files had been freed.
As first built only the capture itself removed its directory, so one that was killed left it there for good.
A stage of an import has another name and the age limit of [ADR 0077](0077-checkpoint-transfer-on-the-host-listener.md).
A machine host started by an earlier build holds no such lock, so a process of this build can remove the capture it is making.
The stage is renamed before its first file is removed, and the older host publishes by renaming the name it had.
So its publication either comes first and stays whole, or fails, and that checkpoint can be taken again.
As first built the files were removed under that name, and the older host could publish what was left without a receipt and answer success.
A removal that is interrupted is finished by the next one.
The operating rule of [ADR 0108](0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md), to stop every older process first, covers it.
`a_capture_removes_what_a_killed_one_left_and_nothing_that_is_held` in `crates/soma-local/src/backend/kvm/checkpoint/stage.rs` covers the rule over ordinary directories, and `a_stage_whose_removal_has_begun_cannot_be_published` the rename; no capture was killed on a KVM host.

## Interrupted restore

A restore holds an exclusive host-local lease from admission through durable Ready publication.
The launcher gives the same lease to the new host process with the checkpoint handoff so the lease cannot disappear if the API exits before that host binds its Instance socket.
The host releases its copy only after reporting Ready or completing cleanup.
Instances share 4,096 lease files, so their number stays bounded, and each Instance locks its own byte of one of them with an open file description lock.
As first built, a restore locked the whole file, and two unrelated Instances whose IDs share three digits refused each other.
A restore now also takes the whole-file lock shared, so that it and a process of the older build, which takes that lock exclusively, still refuse each other during an upgrade.
The kernel releases both locks when the last holder ends, so a crash leaves nothing to clean up.
Once a new caller holds the lease, an exact retry may reap the abandoned host and restore from the same checkpoint and stopped record.
A different operation cannot replay or take over an interrupted restore.

## Authenticated runner

The public runner exposes `POST /api/v1/sandboxes/{id}/restore` using its bearer-key and tenant checks.
It supplies the tenant label from the authenticated principal, and the engine compares that label with the stopped record before admission.
If the runner lost its in-memory entry, it checks the durable owner and reserves a tenant slot before attempting restore.
A successful restore returns the sandbox to the runner's normal lifetime tracking.

## Fork a resident checkpoint

A fork has an authorized source Instance and a distinct, newly allocated destination Instance.
The checkpoint's manifest must match the source and the prepared Generation, and the destination receives its own private writable disk and copy-on-write RAM.
The fork launch page uses schema 4 with the source Instance covered by the page digest.
Ordinary launches and same-Instance restores continue to use schema 3.
An older guest agent rejects the fork page.
The guest accepts a fork only after losing its captured idle control connection and only when the page names that captured Instance and Generation.
It applies the destination hostname and machine ID, refreshes entropy and time, and authenticates a new control session.
The guest keeps its workload processes, files, and scratch mounts.
A fork names the same shape as its source, network included, and the host claims the destination a network of its own (see the amendment below).

The sealed worker uses a distinct `fork` request naming the authorized source and the new launch, with the receipt digest.
The broker opens the artifacts under the source identity and builds a private disk for the destination identity.
Older workers reject the unfamiliar request before running any VM.

The host handoff carries a fork source Instance only alongside the checkpoint operation and the destination lease.
A fork with a missing checkpoint or a source equal to its destination is refused before creating an Instance socket.
An older host rejects the unfamiliar fork field instead of treating it as a same-Instance restore.
A primed host cannot accept either checkpoint operation because the handoff for a primed host carries no recovery lease.

The managed engine validates the source's durable owner, workload identity, Generation, and shape before admitting the destination.
It accepts a source that runs, one that a stop or a destroy is ending, one with a confirmed Stop receipt, and one whose command took its machine down.
As first written, this record named only an active and a stopped source; [ADR 0105](0105-bounded-termination-waits-and-launch-settlement.md) records the others.
The destination lease covers its own write-ahead record and hosted launch; the source remains untouched.
A fork request fingerprint binds the ordinary destination launch to the source and checkpoint.

A fork of a checkpoint that includes a durable volume gives the destination a copy of that volume, whose ID follows from the destination Instance ID alone.
The service records the tenant of the fork as the copy's owner before the launch, and its answer names the copy, because no attach is sent for it.
As first built, it did neither, so no caller knew which volume the destination owned and its tenant could not detach or destroy it.
A fork whose owner cannot be recorded, because the volume store does not answer within 30 seconds, because the volume is recorded as another tenant's, or because a volume of that identity is on the host for another sandbox, is refused before it is launched.
As built after that, such a fork was launched all the same, and its copy could stay without an owner.
A volume the destination already has when the fork begins is recorded as the tenant's only once the fork has succeeded, because the store gives the same copy only to the same fork and the owner records may have been lost in a reboot.
That holds only for a fork whose checkpoint has a durable volume: any other fork does not ask the store, so a volume its destination already has is neither recorded nor named.
One recorded as another tenant's is neither taken nor named.
The volume store finishes a copy whose client has died, so a fork that failed does not say that no copy will come.
While it makes a copy, the store answers a question about that volume, and its destroy, as busy and not as missing.
The owner stays recorded until the store says that the volume is not there and is not being made, and then goes together with the owner of the destination, by the rule of [ADR 0055](0055-release-terminal-machine-records.md).
A fork that fails before the machine host has answered it destroys the copy it made, after its jail is torn down.
That includes one whose machine was Ready and could not be given its shape; as first built such a copy stayed, and a repeat into the same destination was given it with what the guest had written and was refused for its digest.
A copy stays, with its owner, in three cases.
The volume store refuses the destroy while any process still holds the disk, so it stays when the machine is not proven gone.
It stays when the machine host is killed before it can destroy it.
It stays when the machine host answered and the service then rolled the launch back, for example because the destination was destroyed meanwhile, as the volume of a sandbox that ran.
A copy that was there before the fork is never destroyed by it, because the destination may have written to it.

The authenticated runner exposes `POST /api/v1/sandboxes/{source}/fork` on the source host.
The destination ID is derived from the tenant, source, and fork operation ID so a replay addresses the original destination.
A new destination reserves a tenant slot and a replay of an active destination holds its existing slot.
The server derives the durable owner label from the authenticated principal and accepts no owner label in the request body.

## Amendment (2026-11-26): a restored or forked Instance gets its own network

A same-Instance restore and a fork both take a fresh network claim from the host when their shape names a network.
The attachment is the destination's own TAP, and its MAC must equal the MAC on the destination's launch page.
The worker activates the link only after the reconnected guest answers the broker's activation challenge, as an ordinary launch does.
The guest agent applies the new address, MAC and, for a fork, the destination hostname from the launch page when it reconnects.
No source network authority is duplicated: the checkpoint carries no TAP, lease, or activation secret, only the guest's own memory of its previous address, which the launch page replaces.
Earlier text in this record that says a restore or fork begins without a claimed network describes the first implementation and is superseded by this amendment.
