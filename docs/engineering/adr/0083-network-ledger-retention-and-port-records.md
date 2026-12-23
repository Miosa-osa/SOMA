# 0083 - Network ledger retention and recorded ports

Status: Proposed

## Context

The `soma-netd` ledger wrote an assignment and later a release record for every bundle, and removed neither.
Every start, reconciliation and usage snapshot read one pair for each sandbox the host had ever launched.

A published port had no owner after a broker restart.
The translation stays in the kernel, but the reservation was a socket of the process that ended.
The assignment records the requested port only, which is no port at all when the kernel chose it, so the next process could not bind the endpoint again and a later claim could take it.

A replayed release could also return a lease index and a conntrack zone to the pool a second time, after a newer bundle had taken them.

## Decision

### Retention

The ledger is append-only for every assignment that has not been released.
A background thread removes a released record in `crates/soma-netd/src/ledger/prune.rs` when both hold:

- its release is at least one hour old, checked at start and every five minutes;
- no namespace pin, host veth, host table or publication table carries the bundle's short name.

Removal takes the `.ports` file, then `.assigned`, then `.released`, and every reader tests `.released` before it reads `.assigned`.
A pair caught part way through is therefore seen as released or as absent, never as live.

A release for a bundle the ledger does not name is answered complete only when a live inspection finds nothing in the kernel under its short name, and is refused as not assigned otherwise.
The broker cannot tell a pruned bundle from one that never existed, and it checks no owner for that answer, because it touches and recycles nothing.

### Recorded ports

`crates/soma-netd/src/ledger/ports.rs` adds a third record kind, `<bundle>-<generation>.ports`.
It holds the magic `SOMANETP` and the resolved host port of each publication, in order, as big-endian 16-bit values.
A start binds the endpoints of every unreleased publication again before it serves a claim, and renders the same mappings into a restored ruleset.

### Release evidence

- `Ledger::record_release` returns `ReleaseOutcome::Recorded` or `ReleaseOutcome::AlreadyPresent`.
- `ReleaseEvidence` gains the public field `recyclable`.
  It is true only when the release is complete and either wrote the release record itself or released a sterile bundle the ledger never held.
  Only such a release returns the lease index and the zone.
- `ReleaseEvidence::complete` is false when the release record cannot be written, so the caller replays and the replay writes it.

## Consequences

- The ledger's size follows what is live and what was released recently.
- The ledger no longer proves a release older than the retention, and a short name can be used again after its record is pruned.
- A caller of `record_release`, or one that builds a `ReleaseEvidence`, must be updated.
- A caller may now see an incomplete release when only the ledger write failed, and must retry it as before.
- The assignment format and the protocol version are unchanged.
  An assignment written before this change has no `.ports` file; it is recovered when every publication named its port, and is otherwise reported as a warning at start and left without an owner until it is released.
- If a release record is linked but its directory sync fails, the replay finds it already present and recycles nothing.
  The lease index then stays reserved until the next broker restart.
- Reconciliation still does not report a missing or extra publication table, because that needs a new drift code in the protocol.

## Evidence

The author of the change reported that five ledger tests and one release test passed, including `a_released_pair_is_pruned_after_its_retention_unless_the_kernel_still_names_it` and `a_pair_caught_half_pruned_is_never_seen_as_unreleased`.

The live suite, which needs network administration rights, was not run.
The pruning thread, the restart rebind and the recycling rule in the daemon are compile-checked only.
Nothing was run on KVM.
