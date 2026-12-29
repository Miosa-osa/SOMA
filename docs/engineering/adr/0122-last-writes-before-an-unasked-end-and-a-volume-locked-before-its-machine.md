# 0122 - Last writes before an unasked end, and a volume locked before its machine

Status: Proposed

The owner chose this direction on 2026-12-29.

## Context

A machine host ends a machine without `keep_alive` that nobody has addressed for 30 minutes ([ADR 0079](0079-keep-alive-and-jailed-host-liveness.md)), and one whose own listener failed.
It ended both by force, so what the guest had written and its kernel had not yet put on the disk was lost.
Such a machine can stand on a durable volume, which its owner attaches again and finds without those files.

A launch in a jail opens and locks its volume before the machine exists and passes the open file on ([ADR 0053](0053-durable-data-volume.md)).
Without a jail a cold boot opened the volume by its path and took no lock, and a restored or prepared machine opened it on the machine's own thread, without asking the store whose volume it was by then.
A cold boot could therefore write to a volume that another machine was writing to.

## Decision

### A machine that ends without having been asked to writes first

A host that leaves by itself asks its guest to shut down, as a stop does: the guest ends its processes, writes what it holds and acknowledges.
A paused guest is resumed for it.

The guest has 90 seconds.
It is not trusted to be quick or to answer, so the machine is ended when the time is over, whatever the guest did.
In a jail the 90 seconds are the whole wait, because the supervisor counts them and kills the worker.
Without a jail they count from the moment the guest is asked, and an exchange of the host's own that is already on its way comes first and has its own limit.

The time is shorter than the five minutes of a stop, because nobody waits for the answer and a destroy may arrive meanwhile.
A destroy gives a host two minutes to begin with it, so it finds the machine gone instead of giving up.

No guest needs a new agent, because the request is the shutdown every agent already serves.
No route, field or answer changes.

The end of a sandbox's session is not decided here.
Whoever ends it with a stop gets the last writes of the stop, and a forced stop still loses them.
The public runner ends a sandbox at its limit with a destroy, which removes its disk, so there is nothing to keep.

### A volume is locked before its machine starts, in a jail or not

The process that starts a machine opens the volume, locks it and then asks the volume store whether it still belongs to this Instance.
Only then does it build the machine or give the launch to a prepared one, and what it hands over is the open file, never a path.
The machine keeps that file, and with it the lock, for as long as it lives.
Both happen in the process that already held the machine, so no process was added.

A volume that another machine holds is refused as a conflict after the usual wait for a short store operation.
A volume that has gone to another Instance meanwhile is refused as a conflict too.

The question to the store changes nothing, so a store that cannot be reached is asked again for 5 seconds.
A restart of the store in that moment no longer fails a start.
After that the launch is refused as unavailable: it never starts on a volume whose owner it could not confirm.

## Consequences

- A machine that ends for idleness keeps its memory for up to 90 seconds longer when its guest does not answer.
- A request that arrives while the guest writes waits until the host has left, and then finds no machine.
- A machine host of an earlier build that still runs ends its idle machine by force, as before.
- A launch without a jail on a volume that is in use is refused, where it started before.
- A launch waits up to 5 seconds for a store that is down before it fails.

## Evidence

`crates/soma-local/src/backend/kvm/host/serve/last_writes_tests.rs` covers the request to the guest and the limit on a guest that never answers, with the worker's end of the control socket played by the test.
`crates/soma-local/src/backend/kvm/start/tests.rs` launches without a jail on a volume whose lock somebody else holds, and `crates/soma-local/src/backend/kvm/jailed_volume/tests.rs` covers a store that comes back during a start.
Nothing was run on KVM: that a file written just before the idle end is on the volume afterwards, and that a machine starts and restores on the file it was handed, still need a live run.
