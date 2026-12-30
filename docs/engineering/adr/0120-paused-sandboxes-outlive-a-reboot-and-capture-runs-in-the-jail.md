# 0120 - Paused sandboxes outlive a host reboot, and image capture runs in the jail

Status: Proposed

The owner chose this direction on 2026-12-29.

This file holds two decisions of the same day, which do not depend on each other.

## Paused sandboxes outlive a host reboot

### Context

A sandbox is paused to disk by publishing a checkpoint of it and stopping it.
Its resume is admitted from the stopped Instance record, by the rules of [ADR 0058](0058-resident-checkpoints.md).
The checkpoint lies in `SOMA_CHECKPOINT_DIR`, on a disk, and the record lies in the state root, which many hosts keep in memory.
A reboot of such a host left the checkpoint and lost the record, so every resume was answered as a sandbox that does not exist.
A sandbox without a data volume had lost all of its work.

### Decision

#### What is kept

`FileStateStore` writes a second copy of a record that waits for a restore, beside the checkpoints.
`StateRecord::awaits_restore` in `soma` is the new public method that names those records:

- an Instance that was stopped with its cleanup complete,
- an installed recovery of [ADR 0066](0066-recover-a-checkpoint-on-a-replacement-broker.md),
- a restore over either of them that has not published its machine.

A copy is written only while the Instance has a published checkpoint, because nothing else can be resumed.
The record in the state root stays the one that decides.
The copy is read only for an Instance the state root holds nothing of, and is then put back into the state root as it was.

The copies are the files `.discarded-records/<binding>/<instance>` in the checkpoint root.
Every build skips that name when it lists checkpoints.
The binding is a digest of the host's `/etc/machine-id` and the path of the state root.
Two services that share a checkpoint root therefore never take back each other's records, and neither does another host that is given the disk.
A host that gets a new machine identity, or a service that moves its state root, takes nothing back; [ADR 0063](0063-portable-resident-recovery.md) is the way to move a sandbox.

`SOMA_KEEP_PAUSED_RECORDS` set to `0`, `off` or `false` turns this off.
It is on by default wherever `SOMA_CHECKPOINT_DIR` is set.

#### A sandbox is never resumed twice

- The copy is removed, and the removal is synced, before the record of the running machine is written.
  A copy that cannot be removed fails the restore, which rolls the machine back.
- While a restore is under way the copy says so and names it.
  After a reboot only the same restore, sent again, goes on; another one is refused as `OperationConflict`, and a destroy ends the Instance.
  That is the rule ADR 0058 has for a restore whose process died, and it holds because no caller was told that the cut-off restore succeeded.
- The checkpoint alone never admits a resume, also when it is still published after the sandbox was resumed.
- The per-Instance lock, the Instance turn and the restore lease decide between callers as before.

The price is a short window.
A host that goes down after the copy was removed and before the restore was answered loses the paused sandbox, as it did before this change.
The other order would let it run twice.

#### What is trusted, and what is checked

The checkpoint root is trusted as it was: a directory of the service's own user that nobody else can enter.
A root with any permission for its group or for others is not read, and nothing is written there.
The copy is not authenticated with a key.
Whoever can write there can already replace the receipt, the memory and the disk of a checkpoint, and a key on the same host would be open to the same party.
The copy carries a format version, its Instance and a SHA-256 digest of the record, which find damage and a misplaced file, not an attacker.

A resume from a copy passes every check of any other resume.
The engine compares the owner's name, the workload with its Generation, the shape and the backend with the record.
The host compares the Instance, the Generation and the checkpoint with the published receipt, the state with its digest, and the machine with the processor profile.
A caller's tenant is checked against the owner the record names, as before.

The record holds no secret in the clear.
It holds the owner's name, identities, the shape, times, and digests of requests, and the digest of a command covers its environment and its input.
It lies on the same mount as the guest memory it belongs to, in files of mode `0600`, so on an encrypted checkpoint disk it is encrypted as well.
No key of the suspension store is written there.

#### When the record and the checkpoint disagree

| Found | Done |
| --- | --- |
| A record in the state root and another copy | The record decides, and the copy is written again or removed. |
| A copy and no record, with a published checkpoint | The copy is put back. |
| A copy and no record, with no published checkpoint | The copy is removed, because nothing is left to resume. |
| A copy and no record, and the checkpoints cannot be read | The request fails as a store that is unavailable, and nothing is removed. |
| A copy that is damaged or of a newer format | The request fails as corrupt or unsupported, and the file stays for an operator. |
| A record that names another Generation or shape than the checkpoint | The restore is refused, as before. |
| A published checkpoint and neither record nor copy | The sandbox is not found, as before. |

The copies are brought in step when a process first opens the state root, and with each sweep of the terminal records, once a minute.
A pause whose copy could not be written, for example on a full disk, still succeeds, is named on the log, and is tried again by that sweep.

### Upgrade and rollback

- Sandboxes an older build paused are kept from the first start of this build, as long as the host was not rebooted in between.
- A record that has a copy is written into the state root with a line before it that names the copy.
  An older build refuses such a record as corrupt, so it cannot resume, start or destroy that sandbox.
  This is deliberate: an older build does not know the copy, so it would leave it behind after a resume, and the next reboot would let the sandbox be resumed again.
- Before a rollback, start this build once with `SOMA_KEEP_PAUSED_RECORDS=0`.
  It hands every record back in the form older builds read and removes the copies.
  After a rollback without that step the paused sandboxes wait, unharmed, until this build runs again.
- After a reboot an older build finds no record, as before, and leaves the copies alone.
  If it then boots such a sandbox from its volume, and the host is rebooted again before this build runs, the copy is still there.
  Remove `.discarded-records` before this build is started in that case, or start it before the second reboot, when the record in the state root removes the copy.
- A build that knows a newer format is not read by this one, which refuses the copy and keeps it.

### Consequences

- A pause, a resume and the destroy of a paused sandbox each sync one more small file on the checkpoint disk; the cost was not measured.
- The Suspensions of [ADR 0034](0034-per-sandbox-state-and-suspension.md) are not changed: they lie whole in the state root, with their key, and are as permanent as it is.
  A host that uses them needs its state root on a disk.
  Each suspension into a store on `tmpfs` or `ramfs` is named on the log, and is not refused, because it is sound for as long as the host stays up.
- The record of a sandbox's tenant still lies in the state root and is gone after a reboot.
  `soma-api` writes it again when the tenant that is kept beside all of the sandbox's checkpoints names the sandbox, so that tenant can resume it, attach its volume and start it, and any other tenant still reads it as absent.

### Verification

`crates/soma-local/src/file_store/tests/kept.rs` drives the engine over the real store and a stand-in backend, and clears the state root in place of a reboot.
It covers one resume and no second one, a restore that was cut off, an earlier build's records, the switch, a stale copy, a copy that cannot be reached, another host, and damaged and newer copies.
`crates/soma-api/tests/paused_sandbox_after_reboot.rs` covers whose the sandbox is after the reboot.
No host was rebooted and nothing here was run on KVM.

## Image capture runs in the jail

### Context

Every Generation is certified by booting its source machine once and capturing it at the point where the guest agent waits for launch material.
`capture_snapshot` did that in its own process, with the rights of the service that started it.
What it boots is the content of an image, so an image that attacks its host through the machine met no jail there, while the same image met one after every launch.
The service gives the tool none of its credentials, which is not a jail.

### Decision

On a host that jails its sandboxes, the source machine runs in the same jail.

#### Process topology

| Process | Runs | Holds |
| --- | --- | --- |
| `soma-api` | as before | Starts the tool, and reads its exit status and the last line of its errors. |
| `capture_snapshot` | on the host | The paths. It opens the files, builds the jail, sends one request, and publishes the result. It boots nothing. |
| `soma-vmm` | in the jail | Open descriptors and nothing else. It boots the source machine, writes the snapshot, answers once and leaves. |

The jail is the one of a launch: the same launcher, identity, namespaces, empty root, cgroup limits for the shape of the machine, and system call filter.
Its leaf is `soma-capture-<random>`, and its manifest names `/dev/kvm`, the kernel, the initramfs, the root, the private head, the volume placeholder and the control socket.
There is no TAP, because a source machine never had a network.

The worker attests its containment and its release first, and is asked nothing when either is wrong, as in [ADR 0099](0099-worker-states-its-release-before-it-is-asked-anything.md).
The request is `capture`, new in worker control protocol 5.
It names the Candidate and the shape, and carries the files to write: state, memory, console and overlay.
A worker with a kernel in its manifest serves that request and no other, and a worker without one refuses it.

The tool creates memory and overlay with their full length, because the filter admits no call that sets a length.
No system call was added to the filter.

#### The filter during a capture

A sandbox's worker narrows its filter when its machine is Ready.
A capture's worker never does, so its guest runs under the startup filter until the worker is gone.
A cold boot and the read of the machine need calls that the narrow filter leaves out, and the source machine lives for seconds.
The startup filter still kills every call that opens a socket or changes a namespace.

#### What is trusted, and what is checked

- Nothing the worker says about its files is used.
  The tool proves the jail gone first, because the worker holds write access to those files, and then measures their lengths and digests itself.
- Certification checks the state, the Candidate it names and the digests it binds, as before.
- A worker that a guest has taken over can still write a snapshot with a content of its choice.
  That snapshot belongs to the Generation of the same image, and every restore of it runs in a jail.
- The reason a capture failed is printed without control characters, and the console of the guest is guest text, as before.

#### Which hosts

The jail is used exactly where launches are jailed, when `SOMA_JAIL_CGROUP_ROOT`, `SOMA_JAIL_ROOT_PARENT` and `SOMA_VMM_BINARY` are all set.
A host that names a jail it cannot build refuses the capture.
A tool that is given none, or not all three, refuses as well: the settings are in the environment of the service, so a shell without them says nothing about the host.
A host without a jail, such as a build host or a development machine, says so with `SOMA_CAPTURE_JAIL` set to `0`, `off` or `false`, and then the tool captures in its own process and says so on its error stream.
The same value captures without the jail on a host that has one.
Both run the same code for the source machine, so a Generation does not depend on where it was captured.

`soma-api` passes the tool those three settings, `SOMA_JAIL_LOG_DIR` and `SOMA_CAPTURE_JAIL`, and still nothing else of its environment.
Where the service launches its own sandboxes without a jail it passes `SOMA_CAPTURE_JAIL=0`, unless the operator set that variable.
An operator who runs the tool by hand exports the settings of the service.
`capture_snapshot --check-jail` captures nothing and says whether a capture would be refused; `scripts/publish-template-generation.sh` and the other publishing scripts ask it before they compile an image.

### Upgrade and rollback

- Generations that exist are not touched, and the format of a new one does not change.
- `soma-api`, `capture_snapshot` and `soma-vmm` are installed together, as the release archive has them.
  A tool with a worker of another release refuses the capture, and an older tool ignores the settings and captures without a jail.
- A script or an operator that ran the tool without settings is refused until it states them or `SOMA_CAPTURE_JAIL=0`.
  An older tool does not know `--check-jail`, so the publishing scripts refuse it.
- A rollback needs no step.

### Consequences

- A capture needs what a jailed launch needs: root, and a delegated cgroup subtree.
- The snapshot is hashed once more, by the tool.
- Pages of the files the worker writes are charged to its cgroup until they are written back.
  A prepared store in memory cannot write them back, so a capture there can meet the memory limit.
- A tool that is killed takes its worker with it, and can leave an empty leaf and an empty jail root behind.
- A Generation without a writable disk is refused before its machine is booted, and not after.

### Verification

Tests cover the request and its files, the shape of the source machine, the jail's limits and descriptors, the refusal of a worker outside a jail, the settings the tool is given, and the switch.
Nothing here was run on KVM or as root.
On such a host these are still to be shown:

- a jailed capture that is certified and then launched, with and without a volume and a resizable memory region,
- that no call of a cold boot or a capture is killed by the filter,
- that the memory limit is enough for the largest machine,
- that a failed boot returns its console and leaves no leaf behind.
