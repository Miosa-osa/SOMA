# 0121 - Hold the workload around a checkpoint, and write its files on request

Status: Proposed

The owner chose the direction of both parts of this record on 2026-12-29.

## Context

A checkpoint captures a running machine with its memory, and every restore and fork continues from there.
Two gaps were left open in [ADR 0058](0058-resident-checkpoints.md) and [ADR 0067](0067-import-detached-workspaces-for-cold-recovery.md).

The kernel's random generator is part of the captured memory, so every copy of one checkpoint wakes with the same one.
The guest agent refreshes it as its first step, but the captured programs were already running beside it, and in two copies they could draw the same values until then.

A checkpoint also did not ask the guest to write its files to its disks.
A restore loses nothing by that, because the unwritten data is in the captured memory, and a cold recovery that uses only the disk can miss it.

Before this record, a checkpoint sent the guest nothing at all.

## Decision: the workload stands still around every capture

The host asks the guest to hold its programs before it pauses the machine, and tells it to let go the moment the source runs again.
A copy is not told: its agent lets go itself, after it has refreshed the kernel's random source and given the copy its own identity.

### The guest protocol

Guest API level 7 adds one request and one answer, which [the version document](../../product/reference/versioning.md) lists.

| Message | Content |
| --- | --- |
| Host message kind 8, `Hold` | `hold`, with an optional limit in milliseconds for writing files, or `release` |
| Guest message kind 138, `HoldOutcome` | for a hold, whether the programs stand still and what became of the files; for a release, how many milliseconds they stood still |

A host learns the level with the probe of [ADR 0051](0051-guest-api-level-and-ranged-files.md) and never sends the request to an agent of a lower level.

### How the guest holds them

The agent uses the freezer of the version 2 control group hierarchy.
It opens a mount of that hierarchy for itself at boot, before any program of the image runs, so no program can cover or unmount it.
It stops every group below the root, and moves the programs of the root group, which cannot be stopped as a group, into one group of its own for the length of the hold.
It looks again until a look finds nothing new, because a program that still runs can fork meanwhile.
A group that its owner had already stopped, such as a paused container, is left alone and stays stopped.
The agent itself and the kernel's own threads keep running.
An image can have moved the agent out of the root group, as the usual start script of a container engine does.
The agent then returns to the root group before it stops the group it was in, and goes back into it once that group runs again.
If it cannot leave a group, it does not stop that group, and the answer is `incomplete`.
It empties the root group before it stops the others, so that such a script is not stopped halfway.
A program with root rights that moves the agent into a group in the instant that group is stopped can still stop the agent, and ends its own sandbox by that, as it can in other ways.

### Limits against a slow or hostile guest

| Limit | Value | What happens then |
| --- | --- | --- |
| Stopping the programs, in the guest | 2 s | The hold stays and the answer is `incomplete` |
| Each answer the capture waits for | 10 s, for a hold after the caller's limit for the files | The capture goes on without it |
| What a guest still owes after the capture | 2 min | Its session ends, as for any request of the worker's own |
| A hold that nobody ends, in the guest | 30 s | The agent takes fresh random bytes from the hardware device and lets go |

The caller has its checkpoint before the third limit begins, so a silent guest delays neither the host nor the checkpoint by more than the second.
Whatever a guest answers changes only its own programs and the note about its own checkpoint.

When the pause of the machine itself takes longer than the last limit, the agent lets go by itself and still tells the host how long the programs stood still when the release arrives.

The last limit must be longer than the second one and the 15 seconds the host may take to pause the machine, or the programs would run again before the capture.
A guest cannot tell there whether it is the source or a copy that has not been told so yet, which is why it takes fresh random bytes first.

### What the source notices

The programs of the source stand still from the moment the agent stops them until the release arrives.
That is the pause of the whole machine, which a checkpoint always had, with the time to stop the programs before it and one message after it.
`stopped_ms` in the note states it for each checkpoint, as the guest measured it and never more than the host saw pass.
How much longer than before the pause is was not measured, because that needs a KVM host.
Reading the captured files back, which can take minutes, happens after the release.

## Decision: a caller can ask that the guest writes its files first

A checkpoint request may name `flush_timeout_ms`, from 1 to 300000.
The guest then writes every filesystem to its disks before it holds its programs, and the capture goes on whether that worked or not.
A request without it asks for nothing, as before.

The files are written before the hold and not during it, so that the workload does not stand still for a slow disk.
What a program writes between the two is in the captured memory and may be missing from the disk.
A program that must have everything on the disk finishes its own writes before the checkpoint is asked for.

`written` says that the disks took everything.
The guest asks the private head itself, through a descriptor it opened at boot, because the `OverlayFS` root composed over the head does not pass on that a write was refused.
It asks an attached volume the same way, through a descriptor it opened when it mounted the volume.
An ext4 filesystem that shut itself down after an error writes nothing more, and Linux still calls a `syncfs` of it a success and does not show it as read-only.
The guest therefore also asks each disk for an `fsync` of its root directory, which such a filesystem refuses, and answers `failed`.
A volume that was formatted to carry on after an error does not shut itself down, and data it drops because its own structures are damaged can still be missed.
Linux reports a refused write once and then treats the data as written, so after one the agent answers `failed` for as long as that disk stays mounted.
That also holds for a file that was deleted or written again since, which the agent cannot know.

The agent closes its descriptor of the volume before it unmounts the volume, and first waits for a flush that is still writing that volume.
Unmounting would have to write the same data, and the host allows five minutes for both.

The outcome never refuses the capture.
A guest whose flush ran out of time is still writing when it is paused, and its queues hold requests that the device thread never took.
The capture carries those requests of the disks out first, while the guest is paused, and a restored machine learns of them as the source does.
A caller that needs the files on the disk reads `flush` and discards a checkpoint that does not say `written`.

## The note

The answer of a checkpoint carries `guest`, a note of what the guest did.

| Member | Values |
| --- | --- |
| `programs` | `frozen`, `incomplete`, `unsupported` for a guest that cannot hold them, `no_answer`, `unknown` |
| `stopped_ms` | milliseconds, absent when the programs were not held or the release was not confirmed in time |
| `flush` | `not_requested`, `written`, `timed_out`, `failed`, `unsupported`, `no_answer`, `unknown` |

`unknown` is a checkpoint that has no note: an earlier build took it, or a machine host that an earlier build started, or it was imported.

The note is an extended attribute of the published directory and no member of the stored `receipt.json`.
The digest of the receipt authorizes transfers, and an earlier build refuses a receipt with a member it does not know.
So the note does not travel with an export, and losing it costs nothing but the note.

On the loopback listener `guest` is a member of the receipt in the answer and in the list, for a request that states `soma-api-version` 1.19 or later or that names `flush_timeout_ms`.
Every other request is answered as before.
The routes that take a receipt back accept it with `guest` and ignore that member.
The public runner takes no version, so there `guest` stands beside `result` and the receipt in `result` is unchanged.

## Older parts

An older guest is captured as before, and the note says `unsupported`.
It is never sent the request, so it cannot hang on it.
A Generation has to be built again with this agent before its sandboxes are held.

A machine host that an earlier build started ignores `flush_timeout_ms` and leaves no note, so the answer says `unknown`.

The worker control protocol becomes version 5.
A supervisor and a worker of different builds already refuse each other.

There is no switch for the hold.
It needs a new Generation, so each image takes it up when it is built again, and going back to the earlier Generation takes it away.

## Alternatives considered

- A VM generation identifier device lets the guest kernel refresh itself.
  It needs ACPI in a guest kernel built without it, a new device in the machine contract and new Generations, and its driver runs on an interrupt, so a short time remains.
- `SIGSTOP` to every program is seen by parents, shells and debuggers, and a program can be started again by another one.
- Holding only in the copy cannot work, because the captured programs are already runnable when the copy starts.
- Refusing a checkpoint whose programs were not held would take checkpoints away from every sandbox with an older agent.
- Writing the files during the hold would leave nothing unwritten, and would stop the workload for as long as its disk needs.
- Writing the files at every checkpoint would delay every one of them by a time that depends on the guest.

## Consequences

- A program that keeps a random generator of its own, seeded before the checkpoint, still repeats its values in every copy until it seeds it again.
- A few system calls return early with `EINTR` when their program is stopped and started, as they do after `SIGSTOP`.
- `/proc/<pid>/cgroup` names the agent's group for a program that is read during a hold.
- A program in uninterruptible sleep is reported as `incomplete`, and stops before it runs an instruction of its own again.
- A suspension is not held, because it is resumed once and never copied.

## Verification

Unit tests cover the messages, the order of hold, capture and release, a late answer, an older guest, a refused capture, stopping programs that fork, an already stopped group, an agent that was moved into a group, a hold that ended by itself, a file system that does not answer or once refused a write or takes no more, a volume that is unmounted after a flush, the note, and both API routes.
No test here ran on KVM.
Still to be shown on a KVM host with a Generation built with this agent: that the kernel stops and starts real programs and containers, that a sandbox whose start script moved the agent survives it, how long `stopped_ms` is, that two forks of one checkpoint draw different values from their first instruction on, that written files are on the disk, and that a disk which refuses a write makes the answer `failed`.
