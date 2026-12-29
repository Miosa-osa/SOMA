# 0122 - Last writes before an unasked end, and a volume locked before its machine

Status: Proposed

The owner chose this direction on 2026-12-29.

## Context

A machine host ends a machine without `keep_alive` that nobody has addressed for 30 minutes ([ADR 0079](0079-keep-alive-and-jailed-host-liveness.md)), and one whose own listener failed.
It ended both by force, so what the guest had written and its kernel had not yet put on the disk was lost.
Such a machine can stand on a durable volume, which its owner attaches again and finds without those files.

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

## Consequences

- A machine that ends for idleness keeps its memory for up to 90 seconds longer when its guest does not answer.
- A request that arrives while the guest writes waits until the host has left, and then finds no machine.
- A machine host of an earlier build that still runs ends its idle machine by force, as before.

## Evidence

`crates/soma-local/src/backend/kvm/host/serve/last_writes_tests.rs` covers the request to the guest and the limit on a guest that never answers, with the worker's end of the control socket played by the test.
Nothing was run on KVM: that a file written just before the idle end is on the volume afterwards still needs a live run.
