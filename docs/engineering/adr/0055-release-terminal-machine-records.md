# ADR 0055: Terminal machine records are released after a retention window

## Status

Proposed.

## Context

[ADR 0010](0010-durable-managed-lifecycle-state.md) retains terminal operation evidence "according to an explicit bounded replay policy", but no policy was ever written, and neither `StateStore` nor the file store could remove a record.
Every destroyed sandbox, and every launch that failed after it was admitted, left its terminal record in the state root for good.
On host-04 the state root is a 2G tmpfs, and on 2026-10-23 it held 263,782 records, a terminal one about 5.4 KB, and was full ([SOMA#127](https://github.com/Miosa-osa/SOMA/issues/127)).
From then on every create failed its first write with `state_store_failure` (503), and each failure also left an empty Instance directory holding a zero-byte temporary file.

A terminal record was written only after the machine's cleanup completed, so it owed the host nothing.
What it still holds is replay evidence: an exact repeated stop, destroy, or failed launch answers from it, and an inspect answers `MachineStopped` from it.
The public runner never reads it: it mints a fresh operation for every call and answers a repeated destroy from its own memory for ten minutes (`TOMBSTONE_RETENTION`).
The loopback service accepts a caller's operation and Instance identities, so a loopback caller can replay from the record.

## Decision

1. `StateStore` gains `release(instance_id, expected)`, which removes a record only when its durable revision equals `expected` and fails with `Conflict` otherwise, so a release never removes a document newer than the one it judged.
   The file store removes superseded revisions first and the current one last, syncs the removal before it reports it, and removes the Instance directory.
   `StateStore::create` starts a record at a revision no released record of the same Instance had, so a write that read the released record cannot land on the new one.
   The file store takes it from the clock, because a release leaves nothing on disk to count on from, and the in-memory store counts on from the highest revision it released.
   As first built both started at one.
2. The engine owns which records may go.
   `Engine::terminal_census` counts the records and names the terminal ones; `Engine::release_machine` removes a record only when it is terminal at the revision it read, and keeps a record in any other phase.
   A record that cannot be decoded is counted and never released.
   `Engine::has_record` answers whether any record of an Instance is there, in whatever phase and also when it cannot be decoded, which is what the owner rule below reads.
   The record of a suspension whose release did not complete still owes the host that release ([ADR 0105](0105-bounded-termination-waits-and-launch-settlement.md)), so `Engine::release_machine` asks the backend for it again and keeps the record until the backend confirms or answers that it holds nothing of the Instance.
   The sweep asks only once the record is due, and the machine host that can name what is owed leaves by itself after ten minutes, so the sweep's first request usually finds no host, which reads as nothing held ([ADR 0096](0096-egress-windows-on-the-loopback-listener.md)).
   Asking earlier needs a request apart from the release of the record, which the engine does not offer.
   The record of an Instance that a stop, a suspension or a failed command ended is kept while the Instance has published checkpoints, because the service forgets the owner with the record and no tenant could then name the checkpoints to discard them.
   `Engine::checkpoint_owner` answers the tenant such a record names, whatever ended the Instance, and the public runner asks it before it discards a checkpoint it has no index entry for.
   As first built the runner asked `Engine::restore_owner`, which answers nothing for a suspended Instance or a failed launch because neither can be restored or forked from, so their tenant was told `404`.
   A create over the record a suspension or a command left is not refused for them.
   If it then fails, the record of that failed launch is kept for them in turn, and one refused before anything was built puts the record it replaced back ([ADR 0102](0102-required-preparation-refusals-and-keep-alive-on-relaunch.md)).
   The backend is asked by the Instance alone (`Backend::retains_stopped_checkpoint`), because the failed launch may name another Generation than the checkpoints do; the method took the Generation before, and an implementation outside this repository has to drop the parameter.
   Only the record of a destroy is not asked about, because a destroy records itself once nothing is held.
   As first built the record a command left was released all the same: the checkpoints stayed on the host with nobody to name them, and kept their Generation from being pruned.
   It does not wait for the Instance turn, and keeps a record another operation holds.
   The sweep holds its leased facade for as long as the backend takes to answer.
3. The retention rule: a terminal record is released once it has been terminal for ten minutes, counted from the first sweep that saw it terminal.
   `soma-api` sweeps every minute on its own thread, whether or not the runner is configured, with facades leased from the request pool: one lease for the census and one per 256 releases, and a pool with nothing to lend skips the sweep.
   A record left by an earlier process is first seen by the new process's first sweep, so after a restart it is released ten minutes later rather than at once.
   An identity that was launched and ended again starts a new window, also when no sweep ran in between: the census states the revision of each terminal record, and a sweep counts a record only from when it first saw that revision.
   One rule decides about the tenant recorded as a sandbox's owner: the owner is given back when no request holds the identity, no record of the sandbox is left, and no volume of that tenant is bound to the identity.
   Any record keeps the owner, also that of a destroyed sandbox or of a launch that failed, so a repeated destroy still replays its receipt to its tenant.
   Another tenant that names such an identity is refused for as long as the record stays, where before the owner of a failed launch was given back at once although its record stayed.
   A bound volume keeps it because another tenant that took the identity would shut the volume's owner out of it.
   Only a volume that this service has recorded as the same tenant's counts, so an attach that was carried out and never answered keeps no owner until the tenant repeats it.
   With the owner goes the owner that a fork into the identity recorded for its volume, if the host daemon says that this volume is not there ([ADR 0058](0058-resident-checkpoints.md)).
   Both stay while the daemon still copies or deletes that volume, has its volume root off the data mount, or does not answer.
   A failed create, resume, fork, import or attach, and the destroy of a volume, apply the rule at once.
   What they cannot decide, because something holds the identity or the host daemon does not answer, is left to the sweep, which applies the same rule to every recorded owner.
   It reads the owner records themselves and keeps no list of its own, so it also gives back an owner whose volume was attached to another sandbox, and one that an earlier process left.
   Each sweep looks at owners for one second, plus at most a few more for the last owner, and the next sweep goes on where it stopped; one unanswered read of the host daemon ends the looking for that sweep.
   The sweep looks at the owners before it releases records, so the owner of a released record goes about a minute after it, or later on a host whose owners take more than one sweep to look at.
   A record is released without asking the host daemon, so records no longer pile up while it is down; the owners of ended sandboxes then stay until it answers.
   A request holds the identity from before it records the owner until it is answered, and the sweep passes over an identity that is held.
   The hold is kept in the memory of the service and, because a second service may run on the same state root, also as a shared advisory lock on a file in `api/owners/locks` under the state root.
   Sandbox identities that begin with the same two hexadecimal digits share one of 256 such files, as their records share a lock in the state store.
   A sweep, and the release of a record, take that lock alone or leave the identity to a later sweep, and the kernel gives a lock back when the process that holds it dies.
   The service makes the 256 files when it starts and nothing removes them, so a sweep needs no free inode to give an owner back or to release a record.
   A lock that cannot be taken is logged with the identity whose owner or record is kept for it, and the next sweep tries again.
   The sweep asks whether a record is there before it takes the lock, and once more under it, so a sandbox that keeps its record costs no lock.
   An attach and a destroy of one volume exclude each other between two services with a file named for that volume alone, because an attach holds it for as long as the host daemon takes.
   The holder removes that file, so only a service that is killed leaves one, which is empty and goes with the next hold of that volume.
   A request that cannot take its lock is refused with `503 ownership_unavailable`, as one whose owner cannot be recorded is.
   As first built the hold was in memory alone, so the sweep of a second service could forget the owner of a launch the first had not recorded yet, and the tenant was then shut out of its own running sandbox.
   As first built the owner was decided on when the record was released and when the volume it was kept for was destroyed, and what the destroy could not decide was kept in a list in memory.
   An owner whose volume had moved to another sandbox, one whose attach was never answered, and one that a restart took off the list then stayed for good.
4. A create that fails before it publishes a revision removes its temporary file and its Instance directory.
   A read that finds an Instance directory with no revision removes it, which clears the directories earlier failures left.
5. The runner's `/healthz` reports `state_records`, the records the store held after the last sweep, or null before the first one.

## Consequences

- The state root holds the live records plus at most about eleven minutes of terminal ones: at 100,000 creates a day that is about 800 records, about 4 MB.
- After the window a released identity reads as never created: inspect, stop, and destroy answer `MachineNotFound`, a repeated operation no longer replays, and a launch with the same Instance identity creates a new machine.
  The runner's answers do not change, because it never read the record after its own ten-minute memory.
  A loopback caller that retries later than ten minutes gets `404` instead of its earlier answer.
  Its identity is refused to another tenant for up to about another minute, until the owner is given back.
- The window is a constant in `soma-api`, not configuration.
- Another process sharing the state root, such as a `soma` command-line run, does not sweep it; only `soma-api` does.
- Nothing stops two `soma-api` services on one state root: each binds its own addresses, and the second fails to start only when it is given one of the first.
  Both sweep, and the locks above keep either from forgetting an owner the other relies on.
  Only the owners were looked at here; what else each service keeps in its own memory was not.
- A build from before the locks takes and heeds none.
  While one runs on the state root, its sweep can forget the owner of a launch of this build, and the sweep of this build that of a launch in flight there.
  So stop the older service, and wait for its requests to end, before this build starts on its state root, and the other way round for a rollback.
- A launch, a resume, a fork, a restore, an attach and an import each open and lock one file that is already there, and so does a sweep for each record it releases and for each recorded owner that has no record.
  An attach and a destroy of a volume also make, lock and remove one small file, and a volume's destroy locks one of the 256 when the sandbox it names has no record.
  What that costs was not measured.
- A launch waits while the owner or the record of another identity with the same first two digits is given back, which includes one read of the host daemon or one request to the backend.
  In turn the sweep leaves an identity to a later sweep while a launch with the same first two digits is in flight.
- On a state root that had no inode left before a service of this build first started on it, the 256 files cannot all be made.
  The records and owners whose file is missing are then kept, with a line in the log for each, until an inode is free.
- The first sweep after a fix reaches a store with a backlog reads every record once, and releases the backlog ten minutes later in batches.

## Verification

- `soma` `durable_lifecycle::release`: only a terminal record is released, a live one is kept unchanged, a destroy replays until its record is released, a failed launch's record is released, an undecodable record is counted and kept, and a thousand create and destroy cycles with release leave the store empty.
- `soma` `managed_suspend::owed` and `durable_lifecycle::fork`: the record a command left is kept while a checkpoint is, a create replaces it, and its checkpoints can be forked.
- `soma` `managed_suspend::replaced` and `durable_lifecycle::kept`: a create that fails over such a record, is refused for want of a prepared machine, or is left launching, does not lose it.
- `soma-local` `file_store::tests::release`: a release removes every revision and the directory, refuses a stale revision or an absent record, removes a superseded revision a crash left, never removes a record it cannot read, works after a restart, removes an empty leftover directory on first read, and ten thousand cycles from eight stores on one tmpfs root leave only the shard locks.
- `soma-local` `tests/file_store_full.rs`: on a store where no byte can be written, a create fails and leaves nothing behind, and a release still frees a record.
- `soma-api` `retention::tests`: a record is released only after a whole window, records an earlier process left wait one window, a failed release is retried, an identity that ends again starts a new window, a backlog is released in bounded leases, and a busy pool skips the sweep.
- `soma-api` `tests/retention_owners.rs` and `tests/retention_owners/lock_files.rs`: an owner stays while a volume of its tenant is bound and while the sandbox's record is there; one that a volume's destroy could not give back, one whose volume moved to another sandbox, and one an unanswered attach left to a later process each go with a sweep; and a socket that takes the connection and never answers costs a sweep one read, about another owner each time, and holds back no record.
  A sweep releases a record and its owner without making a file, and takes no lock for a sandbox that keeps its record.
  No sweep was run on a state root that has no inode left.
  A second process is held in the middle of an attach on the same state root: a sweep leaves the owner it recorded alone, and gives it back once that process is killed.
  No sweep was run on KVM or against a real `soma-hostd`, and none beside a service of another build.
