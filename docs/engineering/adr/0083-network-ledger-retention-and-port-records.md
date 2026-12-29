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
- An endpoint whose port was refused, because something else holds it, is contested.
  It refuses no claim by itself, but the holder can let go at any time, and the port is then free behind a live translation.
  So a claim's reservation is refused with `PortUnavailable` when another unreleased assignment holds the same port for the same protocol on an address that meets the claim's, even though the bind succeeded: `Ledger::translates` answers that from the ports the ledger knows, kept in memory after one read of the directory.
  Two host addresses meet when they are equal or either is the wildcard, which is when a translation for one matches traffic addressed to the other.
  An IPv6 bind that is not IPv6-only is taken to meet every IPv4 address.
  A port published on `127.0.0.1` is therefore not refused to a publication on `127.0.0.2`.
  An earlier version of this record compared the port and the protocol only, and so refused that second publication although no translation of the first could deliver its traffic.
- The ports the ledger knows are those in a `.ports` file and, for an unreleased assignment a previous process wrote without one, each port a publication of it named.
  An assignment this process wrote that has no `.ports` file has reserved nothing yet, or failed before it could, and is not counted.
  That a claim binding the freed port would in fact have received traffic through the old translation depends on the order of the rules in the kernel's table, which was read and not run; the refusal does not depend on it.
- Every starved and contested endpoint is bound again before each publishing claim and on every prune pass, and is judged anew each time.
  An earlier version of this record said a port another process holds could be left alone because no later claim could reserve it; that held only while the holder lived.
- The broker gives up the endpoints it bound again on every release it answers complete: one that wrote the release record, the replay of one whose record was written but not made durable, and one for a bundle the ledger no longer names.
  The prune pass, at start and every five minutes, also gives up the endpoints of a bundle whose record is released or pruned, so a release answered incomplete and never replayed does not keep its host port bound until the broker restarts.

### What a start could not settle

`crates/soma-netd/src/daemon/startup.rs` reports a failure to settle what a previous process left and serves anyway.
Two of those failures used to leave the broker serving in a state it took for settled.

- A start that cannot read the ledger reserves no live lease index or conntrack zone.
  `Broker::prepare` now reads the ledger again before it hands out the first addresses, and refuses every bundle until that read succeeds, so no claim is taken and the pool stays empty for as long as the ledger is unreadable.
- A bundle claimed with no egress whose base ruleset could not be rendered again, and whose forwarding could not be switched off either, keeps any window the previous process opened.
  So does every such bundle when the start cannot list the ledger, and one whose own record cannot be read.
  A record that cannot be read keeps open no window but its own bundle's: the others are closed from their own records.
  As first built one such record left every window that was open at the restart open, with no timer, until an operator repaired the ledger.
  The prune thread tries those again every five seconds until each is closed or released.
  Only bundles a previous process assigned are tried, and of those none whose egress this process has changed.
  This process remembers each such change until the bundle is released, so the retry closes no window this process opened.
  The start's restore ran before the control socket was bound; the retry runs beside requests.
  It therefore takes the bundle's slot before it touches the bundle, as a release does, and never waits for one: a bundle a request is working on is left for the next pass.
  Once it holds the slot it asks the ledger again, and does not touch a bundle released since it listed it, whose conntrack zone may be another bundle's by then.
  A release that arrives while the retry holds the slot waits for it, and is answered incomplete after ten seconds and then carried out, as described below.
  As first built the retry took no slot, and could flush a zone a completed release had already given to a new bundle.
- The broker's log says each of these: a `WARN` line names the bundles that keep a window and are tried again, a `retry restored` line names those a later pass closed, and the `WARN` lines for bundles that could not be reserved and for published ports that could not be bound at the start now say what the broker does about them.
  A reader that matched the earlier wording of those two lines no longer matches.

The retry was tested with a stand-in for the kernel's answer, in `a_bundle_the_start_could_not_close_is_tried_again_until_it_is_closed`; rendering a ruleset needs network administration rights and was not run.
`the_retry_works_on_a_bundle_only_while_it_holds_its_slot` and `the_retry_never_closes_a_bundle_this_process_assigned` drive the daemon's own retry step with the same stand-in, beside a held slot and after a recorded release.
They show which bundles the retry touches and when, not what the kernel does.
`no_bundle_is_given_addresses_until_the_assigned_ones_are_reserved` covers the lease reservation over a real ledger.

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

### A release is carried out once it was asked

- A peer whose Launch failed after its claim asks for the release once and keeps no name to ask again with, so the broker does not depend on a second request.
- A release waits up to ten seconds for another request on the same bundle and up to nineteen for one of the eight teardown permits.
  When either wait ends without its turn, the broker answers `Released { complete: false }` and goes on waiting, on the same thread, until the teardown has run.
  The peer gets that one answer and no second one.
  The broker ends the connection with it, because the thread that would read the next request is waiting: a peer that asks again connects again, which `BrokerClient` callers in `soma-local` do by themselves.
- A release the same user asks for again while the first is still being served is answered `Released { complete: false }` at once and does nothing.
  It is marked by bundle, generation and user, so a request of another user, which may be refused, never stands in for the owner's.
  As first built a repeat on the same connection was never read, and one on a new connection waited behind the first until that ended, so a stuck teardown gathered one waiting thread for each repeat.
- A release asked again after the first one ended is answered with what came of it.

### A bundle a previous process assigned

After a broker restart only the ledger names a live bundle.
A release was always answered from its unreleased record, and a guest dial and an egress change are answered from it now too.
As first built both were refused as not assigned until the sandbox was relaunched: a tunnel answered a 404 that is not retryable, and an egress change `409 egress_not_active`.

- The record's owner and Instance are checked exactly as the lost assignment's were, and a released record is refused as not assigned.
- The record does not say whether the bundle was activated, so the kernel is asked.
  Forwarding is off when a bundle is prepared and is switched on only by an authenticated activation, so a bundle whose namespace does not forward is refused as not activated, protocol code 16.
- That also refuses a bundle whose base the start could not render and whose forwarding it switched off instead: such a sandbox has no tunnel and no egress change until it is relaunched.
- A bundle recorded under another operator profile than the one the broker serves now is answered too.
  Its lease index may name another address there, so the address is read from the bundle's TAP, and the index is used only when the TAP is gone with its machine.
  The base that a start renders again takes the address from the same place.
  A later change renders the sandbox rules with the protected ranges and resolvers served now, while the host table keeps the uplink and protected ranges the bundle was prepared with.
  So after a change of the uplink an opened window carries no traffic until the sandbox is relaunched.
- The broker does not know which rules a previous process left, so its first change of such a bundle is always applied.
  From then on it remembers what it put in force, and neither the retry of a start nor `Reconcile` takes that window for one nobody asked for.
- An activation is still refused after a restart, because the challenge and the TAP descriptor went with the process.
- A claim asked again after a restart is answered with another bundle, once the earlier one is given back.
  The broker finds the earlier one by the Instance and the operation the claim names, among the records that were unreleased when it first read the ledger.
  Another user is refused as not authorized, and a claim with another context identifier or intent as a mismatch, as for any replay.
  The peer never learned of the earlier bundle, or it would not ask, so nothing uses it.
  One that forwards was activated, and the claim is then refused, protocol code 16, because a machine may run on it.
  The claim is also refused, and the earlier bundle kept, when that cannot be read from the kernel or the bundle cannot be verified gone, so one operation never holds two bundles.
- The same holds for a bundle this process assigned and could not hand over, when its release was not complete either.
  The claim asked again finishes that release first, and is refused while it cannot be finished.
  Nobody was given that bundle, so whether it was activated is not asked.
  As first built that claim was given a second bundle, and the first stayed assigned.
  A claim that is not asked again leaves such a bundle assigned, as before.
  An earlier version of this record said a replayed claim was refused after a restart.
  In fact it was given a second bundle, and the first stayed assigned.

### A claim whose TAP never arrives

- The client answers a claim whose TAP this process had no descriptor left for with the reply and no TAP, and the launch then gives the bundle back.
- A claim whose reply was lost or late is asked for once more on a new connection, for at most 10 seconds a step, and the broker answers it with the same bundle.
- A broker that does not answer the repeat keeps the bundle it had assigned until something names it.
  One that restarted in between gives that bundle back when the repeat reaches it, as described above.
  As first built every such claim left its bundle held.

### A claim made under another profile

The host names the broker's profile in `SOMA_NETD_UPLINK`, `SOMA_NETD_RESOLVERS`, `SOMA_NETD_HOST_ADDRESSES` and `SOMA_NETD_PROTECTED_RANGES`, and the broker takes its own from `--uplink`, `--resolver`, `--host-address` and `--protected-range`.
The digest of a profile covers every one of these values and their order.

- A claim whose intent was admitted under another profile than the broker serves is refused with `InvalidProfile`, protocol code 2, before it takes a bundle, and `Broker::assign` refuses one too.
  The broker's log names the host's variables and its own flags in the line of the refusal.
  An earlier bundle of the same claim is given back first, whatever profile it names.
- One claim under another profile is served: that of a sandbox the broker, or one before it on the same state root, already served under exactly that intent.
  The ledger answers this, from an assignment with the same Instance, owner and intent, released less than about an hour ago or not at all.
  A guest that restarts itself needs it.
  Its machine host reads the variables once, when it starts, releases the old bundle and claims a new one within seconds.
  Refusing that claim would end the sandbox and delete its scratch workspace because an operator changed the profile while it ran.
  The new bundle gets the rules of its intent under the protected ranges the broker serves now, which are dropped before anything is accepted, and the uplink served now.
  It keeps the system resolvers its host was started with, as a sandbox that was not restarted does; one that is in a protected range now answers nothing.
- As first built nothing compared the two at a claim.
  The broker wrote its own digest beside the host's intent, and could not read that record again: after its next restart it prepared no bundle, restored no base ruleset and refused the release of that sandbox, until someone deleted the file.
- The reader of an assignment no longer compares the two digests, so a record written that way is read, reserved and released as any other.
  The digest of the intent itself is still verified.
- `--protected-range` names one address range that no guest may reach, such as the control plane's, and is given once for each range; `SOMA_NETD_PROTECTED_RANGES` lists the same ranges in the same order, separated by commas.
  With neither, the profile and its digest are what they were before the option existed.
- `SOMA_NETD_HOST_ADDRESSES` takes IPv6 addresses as `--host-address` does.
  Before, one such address emptied the host's list, so the host of a broker with an IPv6 host address could never name its profile.
- A launch that stated no egress, which gets the public internet by default, still starts when its claim is refused, without a network, and its effective network says so.
  It has none for as long as that machine runs.
  A launch that asked for a network is refused.

To change the profile, an operator does this in order:

1. Stop sending every create, restore, fork and resume to the host, except those that state their egress as denied without a window.
   Between the next two steps one that asked for a network is refused, and one that stated no egress is served without a network for good.
   A resume of that kind also spends its Suspension, so it cannot be resumed again once the profiles agree.
2. Restart `soma-netd` with the new flags.
   Sandboxes that run keep their network, and can still be dialed, changed and released.
   The restart closes every open egress window, and after a change of the uplink a window opened again carries no traffic until that sandbox is launched again, as described above.
3. Restart every host process that launches, with the same values in the same order in its `SOMA_NETD_*` variables.
4. Send launches again once one that asked for a network has started.

Sandboxes started before the change need not be drained or replaced: the broker serves the claim of one whose guest restarts itself, as described above.
One started in between without a network stays without one, and is replaced if it needs one.

### A guest that restarts itself while the broker cannot serve it

The broker can still fail the claim of such a restart for another reason, for example an assignment that cannot be read or no address left.

- A sandbox that asked for a network is not started again.
  It reads as lost, and its scratch workspace is deleted; a volume keeps its data.
- A sandbox that stated no egress is started again without a network, also when it had one before.
  No caller is told: what its create answered still says that it had one.
  Its machine host writes a line that says so to its log.
  It is left running and not ended, because ending it would delete the workspace that its guest can still read.

### An assignment that cannot be read

One unreleased assignment that cannot be read keeps a broker that starts from preparing any bundle, so every launch that needs a network is refused.
That is needed for isolation: only that record says which conntrack zone, which addresses and which ports its bundle still holds in the kernel, and another sandbox could be given the same ones.
A release of any other bundle is served as before, and the open window of any other bundle is closed as before.
The host ports other sandboxes publish are still translated, but no process holds them until every record can be read.
An egress window of the sandbox itself stays open, so an operator should not leave this for later.

A record also counts as damaged when it names another bundle or generation than its file does, or two different lease indexes where a bundle has one.
As first built the header of a record was believed whatever it said, and one that named conntrack zone 65535 kept the start from ever ending.
The zone is now passed over like any other; it is never handed out.
Only the intent in a record carries a digest.
Its published ports are in that intent, and the host ports they resolved to are in a file of their own, so no port is in the header.
Damage that leaves another possible value in one of the other header fields is still believed:

| Header field | What a broker that starts over the damage does |
| --- | --- |
| Conntrack zone | It can give the zone the bundle really holds to another sandbox, and a release or a closed window forgets the tracked connections of the zone the record names. A release also frees that zone, which can then be given to a new sandbox while another still holds it. |
| Lease index, when both copies are damaged alike | It keeps the wrong index out of use. The one the bundle really holds is still passed over while the host routes it. |
| Owner | It refuses the real owner's release, dial, egress change and claim asked again, and would serve them to the user the record names. |
| Instance | It refuses the dial and the egress change of the real Instance, and names the wrong one in the usage snapshot. A claim asked again is not recognised either, as with the operation. |
| Operation | It does not recognise the claim asked again, so a second bundle is given while the first is still held. |
| Guest MAC address | It renders the rules of a denied sandbox for the wrong address at the start, and those of any other at its next egress change, and the guest's own packets are then dropped. |
| vsock CID | It refuses the claim asked again as another claim. |
| Profile digest, time sample | Nothing: neither is read after the claim. |

Closing that needs a digest over the whole record, which is a new record version that an earlier broker calls damaged, so it needs a rollback rule first; it is not built.

The start writes one line for each such record.

- A record it calls damaged does not mend itself, and only such a record may be removed.
- A record it says could not be read now failed with an error of the kernel, such as no descriptor left (24 or 23) or an input error (5), and may name a healthy sandbox.
  It must not be removed.
  The broker reads the ledger again for every bundle it is asked for, so launches are served once the cause is gone.

A line about a damaged record begins with the name of its files, which is the bundle and its generation, and ends with the Instance the record names.
The Instance is the `instance_id` of the sandbox.
Those bytes may be damaged as well, so they are checked before anything is ended: with `SOMA_NETD_USAGE_SNAPSHOT` set, the snapshot file was not replaced since the ledger could not be read, and its entry whose `bundle` is the first eight characters of the file name states the `instance` too.
If neither names a sandbox of the host, the bundle belongs to one that is not known, and the only safe procedure is to end every sandbox on the host that has a network first.

An operator then does this in order:

1. End the sandbox.
   The host cannot confirm that its network is gone, so the end is reported as not complete, and stays so until step 4; that is not waited for.
2. Stop the broker.
3. Remove every file of the ledger that begins with the name in the line, and forget the host's tracked connections with `conntrack -F`.
   That command also cuts the open connections of the other sandboxes on the host.
4. Start the broker again.
   It removes what the bundle left in the kernel, because a pin no record names and no process holds is one it reaps.
   The end of the sandbox can then be asked for again.

No process stays in the namespace of a sandbox, so the broker cannot tell that one still runs: if the files of a running sandbox are removed, step 4 takes its network away.
This procedure was read from the code and not carried out.

### What a refused claim is to the caller

`kind_for` in `crates/soma-local/src/backend/kvm/network.rs` turns the broker's protocol code into the failure of a launch.

- Codes 2, 5 to 8, 10, 13 and 16 are failures of the broker or of its configuration: a profile that is not the one the host names, privilege, kernel, tool, ledger, transfer, and a state that has to settle first.
  They are `BackendFailureKind::Unavailable`.
- Code 3, no lease left, is `BackendFailureKind::CapacityExhausted`.
- Every other code refuses what the request asked for and is `BackendFailureKind::WorkloadRejected`.
  Before, every code was, so a caller was told that a sound request was wrong.
- A client that has no descriptor or memory left to connect with answers `ClientError::Protocol`, which is `Unavailable`.
  Before, it answered `Unreachable`, which says that the host has no broker and is `BackendFailureKind::Unsupported`.

The loopback listener answers the first two as `503 backend_unavailable` and `503 capacity_exhausted`, where it answered `400 workload_rejected`.
A runner create that waits for its sandbox and named a network only the broker can give still answers a failure of the broker with the final `409 egress_unavailable`.
It answered the same when no lease was left, and now answers that with the retryable `503 SOMA_FAST_LANE_UNAVAILABLE`.
A runner create that answers early reports both as that `503`, as it did before.

## Consequences

- A lease index no bundle could be built on is tried again only after every other one.
  A prepared bundle a start has not reaped still holds its addresses and routes, and as first built the index it holds was the next one tried, so every new bundle could be refused until it was gone.
- Before a bundle is built, the broker reads the host's routes and passes over every index whose lease or transit network is already routed to some link.
  Each free index is looked at once, and when every one is taken the pool is exhausted, protocol code 3.
  Before, the claim that found the pool empty was refused once for each stale bundle it met.
  The `EEXIST` those claims met came only when the stale bundle had its lease route.
  One left by a build that was killed before it added that route, or by a broker with another lease plan, let the new bundle be built with its return route on the stale link.
- The routes of a bundle name their own link, so no other link with the same addresses can take them.
  An address left on a link that is down has no route and does not stand in the way.
  A failed build is the claim's failure at once.
- A temporary file a killed broker left in the ledger directory is neither read as a record nor taken for the record being written when a process id is used again.
- A release that waits is not durable: a broker that stops before its turn leaves the bundle assigned in the ledger, and so does a teardown that ran and was not complete.
  A peer that still holds the bundle asks again; for a failed Launch nobody does, and the bundle stays until something names it.
- The permits are not given in order of arrival, so under a steady stream of releases one of them can wait long after it was answered.
  It holds its connection's thread and the shared side of the lifecycle gate for that time, so a `Reconcile` request waits for it.
  While a `Reconcile` waits, the broker may hold back every other request, a repeated release included.

- The ledger's size follows what is live and what was released recently.
- The ledger no longer proves a release older than the retention, and a short name can be used again after its record is pruned.
- A caller of `record_release`, or one that builds a `ReleaseEvidence`, must be updated.
- `RestoreReport` gains the public field `unreadable`, the bundles whose record could not be read, and `restore_base_rulesets` answers such a ledger with a report where it answered an error.
- A caller may now see an incomplete release when only the ledger write failed, and must retry it as before.
- The assignment format and the protocol version are unchanged.
  An assignment written before this change has no `.ports` file; it is recovered when every publication named its port, and is otherwise reported as a warning at start and left without an owner until it is released.
  Every port such an assignment named is known to the ledger, whether or not the assignment could be recovered, so the refusal above covers it.
  A port it left to the kernel is not known, so the refusal cannot cover that one: a later claim can still be given that port.
  Closing that needs the port read back from the kernel's translation table, which is not done.
- The first publishing claim after a start reads every unreleased assignment that has no `.ports` file, once, and is refused if one of them cannot be read.
- If a release record is linked but its directory sync fails, the replay finds it already present and recycles nothing.
  The replay syncs the directory before it answers, and stays incomplete while that fails; as first built it was answered complete at once, so a power loss could bring the assignment back.
  The lease index then stays reserved until the next broker restart.
- Reconciliation still does not report a missing or extra publication table, because that needs a new drift code in the protocol.
- A host and a broker whose profiles differ served launches before and refuse them now, until an operator makes the two agree.
- A caller that publishes ports must treat protocol code 16 with the reason `published endpoints unowned` as a refusal to retry, and may still claim without publications.
- A host that restarts its broker while it is short of descriptors serves no new publication until the shortage ends.
- A claim can be refused `PortUnavailable` for a port nothing holds at that moment, when an unreleased assignment still translates it on an address that meets the claim's.

## Upgrade and rollback

- The ledger lock, one broker for one state root, is what the retention, the in-memory index of short names and the recovered endpoints all rest on.
  The operating rule: stop the running broker before another build is started on the same state root, and never run two.
- A broker built before the profile was compared at a claim cannot read an assignment written under another profile.
  Such an assignment must be released before a rollback to one.
  This broker writes one too, when a guest restarts itself in a sandbox older than a change of the profile.
- On a host whose broker has an IPv6 `--host-address`, or whose profiles already differ, `soma-netd` and every host process that launches are upgraded and restarted together, in the order above.
  A host process of an earlier build drops its whole `SOMA_NETD_HOST_ADDRESSES` when one entry is an IPv6 address, so it can never name the profile of such a broker.
  The same holds for a broker with a `--protected-range`, which a host process of an earlier build does not know.
  Until it is upgraded, and after a rollback of the host processes alone, its launches that ask for a network are refused, and it reports that as `400 workload_rejected` and not as the `503`; those that stated no egress start without a network.
  A machine host of an earlier build that outlives the upgrade is served when its guest restarts itself, as any other sandbox the ledger names.
- A broker built before this change reads no `.ports` file and prunes nothing.
  After a rollback to one, an automatic host port is again without an owner after a restart, and released records accumulate until this build runs again.
- A broker built before this change that is started over a ledger this build has pruned finds no record of a released bundle.
  It was not checked how such a build answers a release for a bundle it has no record of, so a rollback should be made only when no release is outstanding.

## Evidence

The author of the change reported that five ledger tests and one release test passed, including `a_released_pair_is_pruned_after_its_retention_unless_the_kernel_still_names_it` and `a_pair_caught_half_pruned_is_never_seen_as_unreleased`.

The authors of the later changes reported these tests as passing without privilege, over a real ledger and real loopback sockets.

- `a_start_binds_published_ports_again_and_every_complete_release_gives_them_up` covers the rebind of a recorded automatic port and the release that gives it up.
- `no_port_is_published_while_a_live_translation_has_no_owner` covers the refusal, with a stand-in for the kernel's refusal of a socket, and the retry.
- `a_port_held_elsewhere_at_the_start_is_never_given_to_another_claim` covers a contested endpoint: the holder lets go, a second claim's reservation of that port is refused, and the next admission binds it for its owner.
  It calls the reservation step of an assignment directly, because a whole claim needs network administration rights.
- `a_port_named_before_ports_were_recorded_is_never_given_to_another_claim` covers the same for an assignment with no `.ports` file, written through a second ledger handle as a previous process would have, and shows the same port on another address being given.
- `an_assignment_with_no_port_record_is_answered_from_the_ports_it_named` covers the ledger's answer by address, protocol and port, an assignment that named one port and left another to the kernel, and an assignment of this process that has not reserved.
- `a_release_never_replayed_does_not_keep_its_host_port_for_the_life_of_the_broker` covers the prune pass.
- `one_request_at_a_time_holds_a_slot_and_a_refused_peer_holds_nothing` covers slot custody.
- `a_release_that_outlasts_its_patience_is_still_carried_out_with_nobody_asking_again` covers the early answer, for a taken permit and for a held bundle, over a real socket pair.
  It also shows that the connection ends with that answer, and that a repeat is answered at once and left to the first request.
  Without privilege its teardown fails step by step, so it shows that the teardown gets its turn and not that it removes anything.
- `a_wildcard_publication_translates_only_what_is_addressed_to_the_host` reads the generated rules; it does not show what the kernel does with them.
- `a_short_name_is_answered_from_the_names_the_ledger_wrote_after_one_listing` and `a_released_record_is_kept_while_any_object_of_its_bundle_remains` cover the index and the prune decision.

- `a_bundle_a_previous_process_assigned_is_its_owners_to_dial_and_change` covers the owner, Instance and release checks after a restart, up to the entry of the namespace.
- `a_restarted_daemon_dials_and_changes_a_bundle_the_previous_one_activated` in the live suite carries a dial, an open and a close through the kernel after a restart.
  The daemon in it serves another lease plan and one more protected range than the broker that activated the bundle.
  It passed in a private network namespace of a development container with `CAP_NET_ADMIN`, not in the pinned live-test image.
- `an_index_no_bundle_could_be_built_on_is_tried_after_every_other`, `a_file_left_by_a_killed_broker_is_neither_a_record_nor_in_the_way_of_one` and `a_release_record_that_is_not_durable_is_not_answered_as_present` cover the three ledger and lease rules above.
- `a_claim_that_no_machine_can_use_is_given_back` covers a claim without its TAP, one whose control message was cut short, and one whose first reply was lost, against a stand-in for the broker.
  None of it was run on KVM.
- `addresses_a_previous_process_left_routed_are_given_out_only_once_they_are_free` and `a_route_no_wider_than_a_lease_takes_the_lease_it_is_in` cover which index is passed over, with route tables written by the tests.
- `a_claim_whose_bundle_was_neither_delivered_nor_released_is_not_given_a_second_one` covers a bundle that could not be handed over, up to the refusal of the repeat; its release fails on a pin that is no namespace.
- `a_claim_a_previous_process_assigned_is_not_given_a_second_bundle_beside_the_first` covers the checks of a claim asked again after a restart.
- `a_sandbox_served_before_the_profile_changed_is_not_refused_when_its_guest_restarts` covers the claim of a sandbox the ledger names, and the refusal of the same claim by another user, for another Instance and with another intent.
  The bundle it is given is a stand-in, so it shows that the profile check passes and not that a network works.
- `a_record_that_names_another_bundle_than_its_file_is_damaged` and `a_record_that_names_the_last_zone_does_not_hold_up_the_start` cover the header checks and the zone.
- `a_damaged_record_leaves_open_only_the_window_of_its_own_bundle` covers the start and the retry over a ledger with one damaged record, with a stand-in for the kernel.
- `only_a_damaged_record_is_called_damaged` covers the lines a start writes.
- `a_claim_under_another_profile_is_refused_and_an_older_record_of_one_stays_readable` covers the refusal, that it spends no bundle, and a restart over a record an earlier broker wrote for such a claim.
  The release in it writes the record only, because a teardown needs network administration rights.
- `a_client_out_of_descriptors_does_not_answer_that_there_is_no_broker` runs the client in a process with no descriptor left.
- `only_a_refusal_of_the_request_itself_is_a_rejected_workload` covers what a protocol code becomes.
- `a_restarted_broker_builds_beside_a_stale_pool_and_answers_a_claim_with_one_bundle` in the live suite builds a bundle beside four stale ones, one of them without its lease route, and one assigned one, and then replays the claim of the assigned one through a restarted daemon.
  It passed with the rest of the live suite in private network, mount and process namespaces of a development container, not in the pinned live-test image.
  The build that passed over four taken indices took about 0.04 seconds there, which is no measurement of a production host.

The order of the descriptor limit and the rebind inside `serve` is one line and was checked by reading, because `serve` needs privilege.
The release of a bundle the ledger no longer names is not tested, because its path lists links and tables in the kernel.
The live suite, which needs network administration rights, was not run for the retention change, so the pruning thread's kernel listing and the recycling rule are still not exercised.
The author of this record did not rerun the tests.
Nothing was run on KVM.
