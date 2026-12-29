# 0119 - The runner refuses what it ignores and reports what a tenant keeps

Status: Proposed

The owner chose the direction of every section of this record on 2026-12-29.

## A create that asks for something the runner does not apply

### Context

A runner create that named a `region`, a `workdir`, `tags`, `metadata` or a disk size was answered `201`, and nothing of it was done.
The caller found out later, for example when a command ran in another folder than the one asked for.

### Decision

- `region`, `workdir`, `tags` and `metadata` join the fields a create refuses by name with `400 RUNNER_UNSUPPORTED_REQUEST`.
  The refusal comes before anything is launched.
- A field that asks for nothing is still accepted: absent, `null`, `false`, an empty string, an empty list or an empty object.
  A client library that always sends its default therefore keeps working.
- `disk_mb` and `disk_size_mb` follow the rule `cpu_count` and `memory_mb` already had: the size the sandbox gets is accepted, any other size is refused.

### Consequences

A caller that sent one of these fields with a value and never noticed that it had no effect is now refused.
Accepted fields that say who creates the sandbox or where it is recorded, such as `external_id`, are not part of this decision and are still ignored.

## A limit on the checkpoints a tenant asked for

### Context

A tenant could keep as many checkpoints as the disk of a host had room for, and nothing listed them with their sizes.
One tenant could therefore fill the checkpoint store that every tenant of the host shares.

### Decision

- The limits are a number of checkpoints and a number of bytes on disk, for one tenant on one host.
  They arrive with the other plan limits: in the feed's `tenant_policy` for the public runner, and in the capture request for the loopback API.
  SOMA holds no default, and enforces none that was not sent.
- Only a checkpoint the tenant asked for counts.
  The runner's checkpoint route is always the tenant's; the loopback route says so with `tenant_request`.
- What was asked for is an extended attribute of the published directory, `user.soma.requested`, beside the tenant that [ADR 0093](0093-recorded-launch-shape-and-honest-checkpoint-lifecycle.md) keeps there.
  The receipt is unchanged, because it is covered by a digest and older builds refuse one with a field they do not know.
- A checkpoint is refused before the guest is touched when the tenant is at a limit.
  Otherwise it is captured, measured, and then marked or removed under the lock of the checkpoint root, so two captures cannot both take the last place.
- A capture whose process ends between publication and the mark leaves a checkpoint that does not count.
  Sending its `operation_id` again settles it.
- A refused capture is removed only while it has no mark, and that is decided under the same lock.
  Another attempt of the same request may have found room for it meanwhile and answered with it.
- The removal needs the restore lease of the sandbox, and waits up to one second for it.
  A checkpoint that still cannot be removed is marked, although its request is refused.
  It counts, so its tenant is over the limit and gets no other checkpoint until it discards one.
- The loopback route refuses a `tenant_request` from the platform for a sandbox without an owner record as `checkpoint_tenant_unknown`.
  Kept under the platform's own name, the checkpoints of all such sandboxes would share one limit, and their tenants would not see them.

### Consequences

Checkpoints captured before this change have no mark and never count, so no tenant is over a limit on the day it is introduced.
A capture that is refused for its size has paused its guest for as long as a capture does.
On a store that keeps no extended attributes a capture with a limit is refused as `checkpoint_storage_unavailable`, and one without a limit works as before.

## The disk space a checkpoint takes

### Context

A receipt states the full length of each file of a checkpoint.
Memory files have holes, and the disks are clones that share blocks with each other, so the sum of those lengths is far more than what the checkpoints take.

### Decision

- The size reported is the blocks allocated to the files of a checkpoint, less those an older checkpoint of the same tenant already holds.
  The filesystem names the place of each shared extent, so the overlap is exact and not an estimate.
- Blocks shared with something that is no checkpoint count at the checkpoint, because removing that other file would leave them to it.
- The size is measured when it is asked for and never stored, since discarding an older checkpoint moves shared blocks to the next.

### Consequences

The sum over a tenant's checkpoints is what they take together, and the size of one of them can grow without the checkpoint changing.
A filesystem without extent maps reports shared blocks at every checkpoint.

## The journal says when a sandbox is paused, resumed or resized

### Context

The journal had a line for the beginning and the end of a sandbox and for its commands.
A reader could not tell the time a sandbox ran from the time it was paused, nor see that its size had changed.

### Decision

- A pause, a resume and a resize through the runner each leave a line of the kind `pause`, `resume` or `resize`, and a restore leaves a `resume` unless the sandbox is paused after it, as it is when an earlier restore is sent again.
  The line carries the CPUs, the memory and the disk the sandbox has after the change, read back from the machine's host.
  The size on a `pause` line is read just before the pause, because a machine host of an earlier release gives up on a paused machine it is asked the size of.
- A `pause` line also carries `held_disk_bytes`: the blocks of the private disk and the scratch volume, less those shared with the image or a checkpoint.
  A durable volume is not part of it.
- The line is written inside the call to the host, so a client that goes away does not lose it, and in the order in which the machine made the changes.
- A pause or a resume the host did not confirm leaves a line when the sandbox is found in the asked state, and an unanswered resize leaves one with the size that is now true.
- What cannot be read is left out of the line instead of guessed.
- A paused machine answers a read of its memory, and refuses a change of it without being given up.
- No line of a sandbox follows the line of its destroy: a pause whose sandbox is destroyed before its line is written leaves none.
- The lines are written only while the control plane states runner protocol 3 or later in the `soma-runner-protocol` header of its feed response.
  A control plane that does not know a kind refuses the whole batch, which would stop every line behind it.
- A sandbox that has such a line gets all its later ones, whatever the feed states by then and also after a restart of the runner.
  Each node of a control plane states its own version and the feed moves between nodes, so a resume could otherwise go unrecorded, and its reader would see a running sandbox as paused.

### Consequences

A runner installed before its control plane behaves as before, and the lines begin with the first feed connection to a control plane that states the version.
Every node of a control plane has to accept the new kinds before the first one states the version, and has to go on accepting them after it stops stating it.
A sandbox without such a line that is resized while the feed is on a node that states no version leaves none, and its reader learns the size from its next line.
A pause of a sandbox that is already paused leaves another line, which states no size, so a reader takes the first of a run.
A pause, a stop or an automatic change of size that does not come through the runner leaves none.
The kernel shows the open files of a jailed worker only to a privileged reader, so an unprivileged service writes `pause` lines without `held_disk_bytes`.
