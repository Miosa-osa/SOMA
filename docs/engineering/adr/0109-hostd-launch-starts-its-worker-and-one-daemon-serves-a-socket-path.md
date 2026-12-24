# 0109 - A Launch starts its worker, a restart keeps running Instances, and one daemon serves a socket path

Status: Proposed

Amends: [ADR 0031](0031-persistent-host-runtime-ownership.md)

## Context

`soma-hostd` recorded a launched worker as assigned and never as running.
A restart could not tell a worker that served an Instance from one whose Launch had been interrupted, so it had nothing to keep an Instance by.

`daemon::serve` unlinked whatever was at its socket path before it bound.
A second daemon started on the same path took the socket from one that was still serving.
The comment beside it said the ledger's lock prevented that, and the ledger's lock says nothing about the socket path.

These changes are in the code, they change what a client of the daemon reads and what a restart does, and ADR 0031 and its amendment record none of them.

## Decision

### A Launch starts the worker

`crates/soma-hostd/src/instance/launch.rs` and `crates/soma-hostd/src/pool/start.rs` hold the rule.

- A Launch that has assigned a worker starts its Instance before it answers, and the pool writes a Running record for it.
- A start that fails releases the worker and fails the Launch.
- The worker's phase, as the daemon's `Live` reply states it, is therefore 5, running, for a launched Instance.
  Before, it was 4, assigned.

### A restart keeps running Instances

- A daemon that opens a ledger keeps every worker the ledger shows as running, as an Instance this process adopted and did not launch.
- A kept Instance stays owned and addressable: a lookup by its identity is answered `Live`, and a listing includes it.
- A Launch that names a kept Instance with another operation is refused as occupied.
- A worker the ledger shows as assigned and not running is torn down at the restart as an interrupted Launch.

### One daemon serves a socket path

`crates/soma-hostd/src/daemon.rs` holds the rule.

- A daemon takes an exclusive lock on `<socket>.lock`, a file beside its socket, before it probes, unlinks or binds, and holds it for as long as it lives.
  The file has mode 0600 and is never removed.
- A second daemon on the same path gets `DaemonError::Bind(EADDRINUSE)` while the lock is held, including while the first is between its bind and its listen.
  A lock file that cannot be opened or locked is `Bind` with the errno.
- The daemon also probes the socket with a connect that does not block, for a listener that takes no lock.
  A listener that answers, or whose backlog is full, is `Bind(EADDRINUSE)`; another probe failure is `Bind` with its errno.
- A socket left by a dead daemon, where the connect is refused, is replaced as before.

### The ledger retires in one sweep

Retiring closed workers walks the two queues of the ledger's index once for a whole batch, instead of once for each worker.
The same records are retired.

## Consequences

- A client that read phase 4 as "launched" must read 5.
- An Instance survives a restart of the daemon, and the capacity it holds is counted after the restart.
- The directory of the socket must be writable by the daemon, for the lock file.
- A deployment that restarted the daemon by starting a second one over the first is now refused until the first has exited.

## Upgrade and rollback

- A daemon built before this change takes no lock on `<socket>.lock`.
  A daemon of this build cannot tell such a daemon, caught between its own bind and listen, from a dead one, and would replace its socket.
  The operating rule: stop the running daemon and wait for it to exit before a daemon of the other build is started on the same socket path, in either direction.
- A daemon built before this change wrote no Running record for the Instances it launched.
  By the rule above, the first start of this build over such a ledger treats those workers as interrupted Launches and tears them down.
  This was read from the code and not exercised; a host should be upgraded with no Instance owned by the daemon, or its operator should expect those Instances to end.
- A daemon built before this change that opens a ledger holding Running records was not examined.
  A rollback should be made only when the daemon owns no Instance.
- The ledger's own lock and its retirement files are covered by the amendment to ADR 0031, which forbids two builds on one ledger at the same time.

## Evidence

The authors of the changes reported these tests as passing, with in-process test launchers.

- `an_instance_launched_through_the_runtime_survives_a_restart_and_stays_addressable` and `a_restart_rebuilds_the_committed_capacity_of_every_retained_instance` cover the kept Instances.
- `a_second_daemon_never_takes_the_socket_of_one_that_still_answers` and `a_daemon_still_starting_on_a_path_keeps_it` cover the socket path.
- `old_closed_workers_are_retired_and_open_ones_never_are` covers what a retirement removes; nothing measures its cost.

No test opens a ledger written by an older build.
The author of this record did not rerun the tests.
Nothing was run on KVM.
