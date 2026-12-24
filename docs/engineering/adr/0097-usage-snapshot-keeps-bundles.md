# 0097 - The usage snapshot keeps a bundle until its last bytes are written

Status: Proposed

## Context

With `SOMA_NETD_USAGE_SNAPSHOT` set, `soma-netd` replaces a file every `SOMA_NETD_USAGE_SNAPSHOT_SECS` with the transmit counters of each unreleased bundle.
A control plane meters egress by adding up the differences between snapshots.

The file dropped bundles in three ways, and each lost bytes for a reader of differences.

- A ledger that could not be listed produced a snapshot with no bundles.
  A reader that forgets what it no longer sees then started every sandbox on the host from zero.
- A bundle whose namespace or counters could not be read was left out of that one snapshot, with the same effect for that sandbox.
- A released bundle was never written again.
  The bytes it sent after its last snapshot appeared only in a log line, and a bundle that lived for less than one interval was never written at all.

A bundle released from its ledger record, which is how every bundle is released after a broker restart, did not have its counters read at all.

## Decision

The file stays `"version":1`, and every change is one a version 1 reader already tolerates.

- When the ledger cannot be listed, no snapshot is written.
  The previous file stays, and `sampled_at_unix_ms` says how old it is.
- A bundle whose counters cannot be read is written with the last counters that were read, and the entry carries `"stale":true`.
  A bundle whose counters were never read is left out.
- A released bundle is written with the counters read just before its teardown, and the entry carries `"released":true`.
  It is written in every snapshot for five minutes after the release, and in at least one however long the interval is.
- Released entries come before unreleased ones.
  A reader that keeps one entry for an Instance therefore keeps the live bundle of a sandbox that was started again.
- A bundle is never written both as released and as unreleased in one snapshot.
- A bundle that was written as released is never written as live or stale again.
  The ledger keeps the record of a release that was not complete, so the bundle can be listed long after its final counters have left the snapshot, and counters read then can be lower than the final ones.
- `release_record` reads the counters through the namespace pin before it tears the bundle down, as `release` does through its handle.

The final counters are kept in the daemon's memory, at most 4096 of them, and only while a snapshot is configured.

## Consequences

- A reader must tell a stale file from a fresh one by `sampled_at_unix_ms`.
  A file that stops changing now means the ledger cannot be read, and no longer only that the daemon stopped.
- A reader should process the entries in order and treat `"released":true` as the last value of that bundle.
  A reader that ignores the mark still reads a correct cumulative value, because the entry has the same members as any other.
- A daemon restart loses the final counters it had not yet carried for five minutes.
  The counters of unreleased bundles are in the kernel and are not affected.
- A bundle whose teardown could not read its counters is not written as released.
  Its last unreleased entry is then the last a reader sees.
- The bytes a bundle sent before a reader's first snapshot of it are for the reader to decide.
  A bundle that first appears after the reader's first snapshot started from zero, so its whole counter is new.

## Evidence

The tests in `crates/soma-netd/src/snapshot/tests.rs` cover the assembly of one snapshot, a released bundle the ledger still lists in later snapshots, the retention of released bundles and the rendered marks.
They do not read a kernel counter.
The read added to `release_record` uses the same calls the snapshot uses for an unreleased bundle, and was not run on a host with network namespaces.
