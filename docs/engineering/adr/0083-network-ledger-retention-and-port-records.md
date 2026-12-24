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
The broker raises its descriptor limit before that rebind; as first built it raised the limit afterwards, so the rebind ran under the default soft limit.

### A publication whose endpoint has no owner

`crates/soma-netd/src/daemon/endpoints.rs` holds the rule for an endpoint the start could not bind again.

- An endpoint that could not be bound because the kernel gave no socket, for example `EMFILE` or `ENFILE`, is starved: its translation is live in the kernel and its port is free for anyone to take.
- While any unreleased assignment is starved, or the start could not read the ledger at all, a claim that publishes a port is refused with `InvalidState("published endpoints unowned")`, protocol code 16, before it takes a bundle.
  Each such claim first tries the starved binds again, so the refusal ends when sockets are available or those bundles are released.
- A claim that publishes nothing, and the replay of a claim already assigned, are not refused.
- An endpoint whose port another process holds is reported as a warning and left without an owner until its bundle is released, at the start and at a later retry alike.
  It is not starved and refuses no claim, because no later claim can reserve that port either.
- The broker gives up the endpoints it bound again on every release it answers complete: one that wrote the release record, the replay of one whose record was written but not made durable, and one for a bundle the ledger no longer names.
  The prune pass, at start and every five minutes, also gives up the endpoints of a bundle whose record is released or pruned, so a release answered incomplete and never replayed does not keep its host port bound until the broker restarts.

### The wildcard address

`PublishedPort::new` treats a stated address of `0.0.0.0` as the wildcard, as it treats no address.
Its rules match a destination the host owns, `fib daddr type local`.
Before, a stated `0.0.0.0` rendered a rule on `ip daddr 0.0.0.0`, which matches nothing.

### Short names

The ledger answers whether a short name is known from an index in memory, read from the directory once in the life of the process.
It relies on the lock that gives one state root one broker.
A file that anything else places in the ledger directory after the first lookup is not seen until the broker restarts.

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
- A caller that publishes ports must treat protocol code 16 with the reason `published endpoints unowned` as a refusal to retry, and may still claim without publications.
- A host that restarts its broker while it is short of descriptors serves no new publication until the shortage ends.

## Upgrade and rollback

- The ledger lock, one broker for one state root, is what the retention, the in-memory index of short names and the recovered endpoints all rest on.
  The operating rule: stop the running broker before another build is started on the same state root, and never run two.
- A broker built before this change reads no `.ports` file and prunes nothing.
  After a rollback to one, an automatic host port is again without an owner after a restart, and released records accumulate until this build runs again.
- A broker built before this change that is started over a ledger this build has pruned finds no record of a released bundle.
  It was not checked how such a build answers a release for a bundle it has no record of, so a rollback should be made only when no release is outstanding.

## Evidence

The author of the change reported that five ledger tests and one release test passed, including `a_released_pair_is_pruned_after_its_retention_unless_the_kernel_still_names_it` and `a_pair_caught_half_pruned_is_never_seen_as_unreleased`.

The authors of the later changes reported these tests as passing without privilege, over a real ledger and real loopback sockets.

- `a_start_binds_published_ports_again_and_every_complete_release_gives_them_up` covers the rebind of a recorded automatic port and the release that gives it up.
- `no_port_is_published_while_a_live_translation_has_no_owner` covers the refusal, with a stand-in for the kernel's refusal of a socket, the retry, and a starved endpoint that another holder took.
- `a_release_never_replayed_does_not_keep_its_host_port_for_the_life_of_the_broker` covers the prune pass.
- `one_request_at_a_time_holds_a_slot_and_a_refused_peer_holds_nothing` covers slot custody.
- `a_wildcard_publication_translates_only_what_is_addressed_to_the_host` reads the generated rules; it does not show what the kernel does with them.
- `a_short_name_is_answered_from_the_names_the_ledger_wrote_after_one_listing` and `a_released_record_is_kept_while_any_object_of_its_bundle_remains` cover the index and the prune decision.

The order of the descriptor limit and the rebind inside `serve` is one line and was checked by reading, because `serve` needs privilege.
The release of a bundle the ledger no longer names is not tested, because its path lists links and tables in the kernel.
The live suite, which needs network administration rights, was not run, so the pruning thread's kernel listing and the recycling rule are still not exercised.
The author of this record did not rerun the tests.
Nothing was run on KVM.
