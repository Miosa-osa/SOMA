# 0120 - Paused sandboxes outlive a host reboot

Status: Proposed

The owner chose this direction on 2026-12-29.

## Context

A sandbox is paused to disk by publishing a checkpoint of it and stopping it.
Its resume is admitted from the stopped Instance record, by the rules of [ADR 0058](0058-resident-checkpoints.md).
The checkpoint lies in `SOMA_CHECKPOINT_DIR`, on a disk, and the record lies in the state root, which many hosts keep in memory.
A reboot of such a host left the checkpoint and lost the record, so every resume was answered as a sandbox that does not exist.
A sandbox without a data volume had lost all of its work.

## Decision

### What is kept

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

### A sandbox is never resumed twice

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

### What is trusted, and what is checked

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

### When the record and the checkpoint disagree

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

## Upgrade and rollback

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

## Consequences

- A pause, a resume and the destroy of a paused sandbox each sync one more small file on the checkpoint disk; the cost was not measured.
- The Suspensions of [ADR 0034](0034-per-sandbox-state-and-suspension.md) are not changed: they lie whole in the state root, with their key, and are as permanent as it is.
  A host that uses them needs its state root on a disk.
- The record of a sandbox's tenant still lies in the state root and is gone after a reboot.
  `soma-api` writes it again when the tenant that is kept beside all of the sandbox's checkpoints names the sandbox, so that tenant can resume it, attach its volume and start it, and any other tenant still reads it as absent.

## Verification

`crates/soma-local/src/file_store/tests/kept.rs` drives the engine over the real store and a stand-in backend, and clears the state root in place of a reboot.
It covers one resume and no second one, a restore that was cut off, an earlier build's records, the switch, a stale copy, a copy that cannot be reached, another host, and damaged and newer copies.
`crates/soma-api/tests/paused_sandbox_after_reboot.rs` covers whose the sandbox is after the reboot.
No host was rebooted and nothing here was run on KVM.
