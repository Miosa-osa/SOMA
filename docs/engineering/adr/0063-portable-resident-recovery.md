# 0063. Portable resident recovery

Status: Proposed

## Context

Resident checkpoints can contain a mounted workspace in addition to guest RAM, machine state, and the writable system disk.
The current host can restore a workspace checkpoint into a new sandbox when the original owner records still exist on that host.
It refuses a mounted checkpoint on the same sandbox ID, and a separate host cannot import the checkpoint without copying the source's live registry records.

## Decision

Keep recovery authorization in the broker and workspace ownership in the host volume store.
A point-in-time recovery can replace a workspace backing only if the destination disk is detached and the broker has reserved that sandbox and disk for this restore.
Keep the current backing available as the rollback version until the recovered worker is ready and the broker records successful recovery, and after that for as long as "What a restore leaves, and for how long" below says.
An ordinary restart of a stopped sandbox continues to boot its current disk.
A linked restore operation is the only path that publishes a replacement backing.

The source broker exports one immutable checkpoint and supplies its manifest and receipt to storage.
The receipt binds the source sandbox, tenant, checkpoint operation, Generation, machine shape, and geometry and digest of every artifact.
Managed storage seals all artifacts with authenticated encryption and publishes the checkpoint manifest after verifying each uploaded object.
Bulk transfer uses bounded streaming and does not expose private host paths through the API.

A destination import requires authorization for the exact tenant, source checkpoint, target sandbox, and restore operation.
It checks the authenticated manifest, installed Generation, geometry, compatible host profile, resource reservation, and each artifact before making the import visible.
The destination creates host-local ownership records from that authorization.
When the checkpoint's CPU template differs from the host, the restore refuses the placement before copying workspace bytes.
The checkpoint remains available for a compatible host.
The worker independently validates its descriptors and the full compatibility profile before bringing a guest online.
It reconstructs the virtual machine instance with fresh local host capabilities and guest authentication.
Source registry files, leases, network state, encryption key records, and arbitrary archive member paths are outside the import contract.

The host records the restore intent durably before handing off the staged disk and leaves the old workspace untouched while the restored worker is starting.
An uncommitted restore can be cleaned up without writing the old backing; "A stage nobody will finish" below says by whom.
After readiness, publication uses one durable volume-store transition with an expected prior backing and a fixed operation ID.
An exact retry observes the staged or committed operation, and a different request cannot reuse its disk or operation.
If readiness was published but the final response was lost, a replay returns the committed result.
An interrupted, uncommitted restart recovers the prior backing before allowing a new operation.
Rollback is separately authorized and requires the recovered worker to have stopped and released the replacement disk.

The restore request binds the existing workspace ID along with the source Instance, Generation, checkpoint digest, and restore operation.
The volume store stages the verified copy on its encrypted filesystem and records the original inode, replacement inode, and current sidecar transition before the worker receives the staged path.
Publication verifies the original version and the recovered worker's disk lock.
The store links and syncs the previous backing before it renames the staged file onto the active path.
Rollback uses the inverse operation with the worker stopped and keeps a link to the displaced backing and its later writes.
These file operations preserve both versions across interruption.
The broker owns the separate lifecycle decision to publish an attached sidecar and admit the recovered Instance as active.

## Acceptance

Prove that a checkpoint created with a mounted disk retains the original process and its saved files after the source shuts down.
Write a distinct file marker after capture and verify the former disk remains available on failure and through an authorized rollback.
Reject modified artifacts, mismatched shape or Generation, a different tenant, and a replay with a changed destination.
Recover from termination before staging, during transfer, before publication, and immediately after publication.
Run the managed S3 backup and restore on two physical hosts using the intended release binary and image.

## Interrupted publication

Only the broker holding the exact pending restore intent and exclusive Instance lease may reconcile an unacknowledged publication.
The broker first confirms the previous worker has stopped.
The volume store records the attachment revision before replacing the backing and accepts reconciliation only at that revision or at the original detached revision.
Reconciliation restores the original backing, keeps the replacement and its writes in private history, and permits the same authorized operation to stage a fresh copy.
A completed restore replays its durable ready receipt without rolling its disk back.

## The steps of a restore

Each step is synced before the next one begins.
The revision is the last transition in the volume's sidecar, and every operation that hands the disk to a machine replaces it.

| Step | What is durable | What reconciliation does |
| --- | --- | --- |
| Staged | `.restore-<operation>` with its intent and the replacement; the volume is untouched | Discards the replacement |
| Armed | `attached-revision`, chosen before anything is replaced | Discards the replacement |
| Linked | The preceding disk also as `previous.img` | Discards the replacement; the preceding disk is still the volume |
| Published | The replacement renamed over the volume, the sidecar as it was | Puts the preceding disk back |
| Attached | The sidecar attached, at `attached-revision` | Puts the preceding disk back |
| Answered | `answered`, written once the broker's record holds the restored machine as running | Does nothing: the restore is complete, and the disk belongs to its owner |
| Noted | `detached-revision`, the sidecar as in the attached step; never written for an answered restore | Puts the preceding disk back |
| Detached | The sidecar detached, at `detached-revision` | Puts the preceding disk back |
| Anything else | A sidecar at a revision none of these steps wrote, or a volume of another Instance | Refuses, and leaves every file where it is |

Three actors move a volume through them: the launch that restores, under the Instance turn and the restore lease; whoever ends or repeats that launch, under the turn once it is released; and a detach, which may come at any time and takes the disk's lock.
The broker's record is written first, and the store is told after it (`WorkspaceRestoreAnswered`), so `answered` is only ever written for a restore whose record says that it runs.
That message is sent once more when nobody answered it, and again when the caller repeats a completed restore, and it can still be lost.
A restore without `answered` may therefore be complete all the same, and the store takes its absence as proof of nothing: it keeps such a restore's files, and reverts it only for a caller whose record says that nobody was answered.

A crash between two steps leaves the volume at the earlier one, which the table answers for.
A crash after the record and before `answered` leaves a complete restore that nothing reverts, because no record asks for it, and whose preceding disk is kept.

As first built a detach wrote a revision that reconciliation did not know.
The store accepts a detach over an unanswered restore from whoever asks it, and after one the start that should have put the preceding disk back was refused for good, and the disk stayed in `previous.img`, which no route serves.
The API does not send that detach: over an unfinished launch it reads the record first, answers a detach by name with `409 volume_requires_stopped_sandbox`, and leaves the volume as it is after a stop or a destroy that keeps the Instance.
Such a destroy logs that and succeeds; such a stop ends what the launch built and is answered with that `409`.
So this was met only by a client that asks the daemon itself.
A detach of a published restore now records its revision first, and a detach of a volume that is already detached keeps the revision it finds.
A detached volume at that revision was handed to nobody since: an attach and a start write a new revision before they answer with the disk.
A live attach answered with the disk before it wrote anything, so it now writes a new revision first as well.

Handing the disk out makes the reversal impossible, so the API asks the engine's records before it does.
A create that names the volume was refused by the engine, but only after the volume had been opened, and the restore sent again was then refused until the sandbox was destroyed with its checkpoints discarded.
It is now refused with the same `409 state_conflict` before the volume is opened.
An attach by name for the Instance of the restore is refused as the detach is, and one that would move the volume to another Instance is refused with `409 VolumeBusy`.
As first built that move was accepted, and it ended the restore in the same way.

- What counts is a record left launching over a stopped record or an imported recovery whose fingerprint is not that of a start on the present disk of this volume.
  A start on the present disk replaces nothing, so the same create sent again, another create over it and a move of its volume are answered as before.
- The daemon says which Instance a volume belongs to only when it is asked about the Instance.
  So the attach reads every record on the state root, and asks the daemon only about the Instances with such a restore.
- An Instance whose record cannot be read may have one.
  A create of it is refused with the store's failure, and an attach that would take its volume away with `VolumeBusy`.

The limits that leaves: a client that asks the daemon itself, or a service on another state root, is not refused.
A create and a restore through the loopback API hold the identity against each other, but the public runner's restore does not hold it, and neither does an attach to another Instance, so a restore that begins, publishes and dies between the look at the record and the opening of the volume is still missed.

## A stage nobody will finish

A staged replacement keeps every other operation on its volume waiting as busy, and only the restore that made it, or its reconciliation, ended it.
As first built three losses left it for good: the checkpoint was discarded before the same restore was sent again, which was read as nothing staged; the sandbox was destroyed with its checkpoints discarded; and a reboot cleared the state root.
The volume could then be neither read, attached nor destroyed.

- A restore that names a checkpoint which cannot be opened is refused before the stopped record is replaced, under the restore lease that keeps the checkpoint from being discarded meanwhile.
  As first built the record was replaced first and the launch then failed, so a host that could not answer the question below was left with a sandbox that neither ran nor was stopped, and its good checkpoints were out of reach.
- A reconciliation whose checkpoint is gone names the restore by its Instance and operation instead (`WorkspaceRestoreSettle`).
  The store checks the same recorded inodes and revisions; what it no longer checks is that the caller can state the checkpoint's digest.
  It looks for the operation on every volume, so a restore whose volume has moved to another Instance is refused, where it was first answered as nothing staged.
  A store whose root is not on the encrypted data mount answers that nothing was staged only while its records, which are kept off that mount, name no volume.
  Otherwise the mount may be the one that is missing, and it refuses.
- A copy of the checkpoint goes on after the worker that asked for it has died, and nothing on the volume shows it before it is whole.
  As first built a reconciliation meanwhile was answered as nothing staged, and the copy then left a stage that nobody would finish.
  The store now remembers each restore it is copying for, and a copy whose restore was settled is thrown away when it ends.
  The same restore may be sent again at once: it makes a copy of its own.
- A destroy that ends an unanswered restore and keeps nothing asks for the same reversal, because no repeat will be admitted that would.
  When nobody answers, or the store is busy, off its mount or could not read or write its files, the destroy fails with `VolumeBusy` and the record stays as it is, so the destroy sent again asks again.
  As first built a store that could not read or write, for want of room for example, was taken to have refused for good, and the only record that could ask again was replaced.
  A refusal the store would repeat, such as that of a disk something else has had since, does not keep the sandbox: it ends, and what the restore left stays on the volume.
  As first built one attempt was made, its failure was dropped, and the record that could have asked again was replaced.
  A published restore is reverted there as well, so the volume holds the disk it had before a restore nobody was answered for.
- A stage records the boot it was made under.
  When `soma-hostd` starts and finds one of an earlier boot, no worker or launch of it can be alive, so the replacement is discarded, if the volume still is the file and the revision it was staged over.

A store whose files stay damaged refuses that destroy each time.
Nothing gives up on its own after a number of attempts, because the store cannot tell such a damage from a disk that is full for an hour, and giving up abandons the disk a customer had.
The way out is an operator's:

1. The service logs `what the unfinished start <operation> of <instance> left on its volume was not reverted` for each attempt.
2. Repair what the daemon cannot read or write, such as a full or failing data mount, and send the `DELETE` again.
3. If the damage is in the restore itself, stop `soma-hostd`, move the directory `.restore-<operation>` out of the volume's directory to another place on the same encrypted mount, outside the volume root, and start `soma-hostd` again.
   The store then finds nothing to revert, and the `DELETE` sent again ends the sandbox.
4. The volume keeps the disk it has, and what the moved directory holds says which one that is:
   - With `volume.img`, the volume has the disk from before the restore.
   - Without `volume.img` and without `displaced.img`, it has the restored disk, and `previous.img` is the preceding one.
   - Without `volume.img` but with `displaced.img`, a reversal began, and may have put the preceding disk back before it failed.
     Compare the inode of `previous.img` with that of `volume.img` in the volume's own directory, before anything copies either file.
     If they are the same file, the volume has the disk from before the restore, and `displaced.img` is the restored one.
     If they are not, the volume still has the restored disk, `previous.img` is the preceding one, and `displaced.img` is only another name of the volume's disk.

   Nothing is deleted, so which disk the customer gets back is decided with both at hand.

Only a copy of a checkpoint is discarded, never the volume's own disk.
A stage of this boot whose record was lost in another way stays busy until the next boot: the store does not guess that its restore is over.
A restore that was already published when a reboot cleared the state root is not reverted, because nothing is left that says whether it was answered.
A host whose service names no `soma-hostd` socket is taken to have staged nothing.

## What a restore leaves, and for how long

As first built the disk each restore replaced stayed until the volume was destroyed, so repeated stops and restores filled the volume root for every tenant.
When a restore under another operation is staged, and before its room is measured, the store now removes the `previous.img` of every restore of that volume that is marked `answered`, and the private history of every reverted one with the writes of its unanswered guest.

It keeps the files of every restore that is not marked, for as long as the volume exists and whoever owns it.
As first built it inferred that a restore was settled from the revision of the volume, so a volume that had been detached and attached for another Instance lost the only copy of the disk an unanswered restore had replaced.
A volume that is restored again and again, and whose restores are all marked, therefore holds its own disk and the one its last restore replaced, until the next is staged.
A plain start or an attach between two restores removes nothing.
A lost mark costs the room of one disk until the volume is destroyed.
The offline rollback reaches only a restore whose files are still kept.
The removal is not at publication or at a detach, because a reconciliation may still need the file then.

## Upgrade and rollback of these records

`detached-revision`, `staged-boot` and `answered` are new files in the directory of a restore.
A `soma-hostd` from before them ignores all three.

- An older daemon answers `WorkspaceRestoreAnswered` as an unknown request, and an older service never sends it.
  Either way nothing is marked and nothing more is removed than before.
- A restore that completed before the upgrade is not marked, unless its caller repeats it, so its preceding disk is kept until the volume is destroyed.
- An older daemon does not read `answered`.
  It reverts only what a service asks it to, and a service whose record holds the restored machine does not ask.
- An older daemon refuses to revert a restore that this one detached, as it refuses its own.
- An older daemon does not write a new revision before a live attach.
  A live attach needs a running sandbox, whose record says that its restore was answered, so no reconciliation should follow; two builds were not run against one volume root to show it.
- A stage an older daemon made names no boot.
  This one records the boot it first sees the stage in, so the reboot after that ends it.
- A restore that was detached before the upgrade is refused as before, and is found with its preceding disk still in `previous.img`.
- An older daemon answers `WorkspaceRestoreSettle` as an unknown request.
  A restore of a checkpoint that was never there is refused before that question, so it leaves the stopped sandbox as it was with either daemon.
  What remains is a restore that was cut off and whose checkpoint was discarded before it was sent again: it stays unsettled until the daemon is upgraded, and a destroy of its sandbox ends it without the reversal, so a stage is left to the first boot under a daemon that ends them.
  Asking an older daemon which volume the Instance owns was not chosen as a substitute: it answers none when the volume has moved to another Instance as well.
- An older service with this daemon still reads a discarded checkpoint as nothing staged; the next boot ends such a stage too.

## Evidence for these records

The tests in `unanswered.rs` and `superseded.rs` under `crates/soma-hostd/src/volume/store/checkpoint/replace/tests/` drive a directory store with small files in place of disks, and a lock held by the test in place of a worker.
`a_destroy_that_keeps_nothing_settles_the_start_it_ends` in `crates/soma/tests/durable_lifecycle/kept.rs` and `a_restore_of_a_checkpoint_that_is_gone_leaves_the_stopped_record_alone` in `crates/soma/tests/durable_lifecycle/settlement.rs` drive the engine with a test backend, and `a_restore_is_settled_only_by_a_store_that_says_so_and_asked_again_while_it_may_yet` in `crates/soma-local/src/backend/kvm/jailed_volume/tests.rs` drives the client against a scripted daemon.
`only_an_unfinished_restore_reads_as_one` in `crates/soma/tests/durable_lifecycle/recorded.rs` tells a restore from a start on the present disk, `a_create_over_an_unfinished_restore_is_refused_before_its_volume_is_opened` in `crates/soma-api/tests/volume_destroy.rs` drives the route over a test facade, and `a_volume_is_not_moved_away_from_a_sandbox_whose_restore_may_be_unfinished` in `crates/soma-api/src/local/workspace/moved_tests.rs` drives the production facade over an unreadable record and a scripted daemon.
`a_damaged_restore_is_settled_once_it_is_moved_out_of_its_volume` in `unanswered.rs` takes the operator's third step.
No test cuts a real restore off or reboots a host, and nothing was run on KVM.
