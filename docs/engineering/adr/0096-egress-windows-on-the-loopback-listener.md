# 0096 - Egress windows on the loopback listener

Status: Proposed

## Context

A sandbox created through the public runner under `/api/v1` can name its egress in a `network` object, and a sandbox created `windowed` can have the public internet opened for one call and closed again.
The loopback listener under `/v1` had neither.
`CreateSandboxBody` refuses unknown fields, so a create that carried `network` was answered `400`, and no route below `/v1/sandboxes/{instance}/network` existed.

The MIOSA control plane reaches a host through the loopback listener only.
Its approval-gated agent runs create a sandbox denied and windowed and open a window for each approved call, so on a SOMA host that feature could not work.
It failed closed: the create was refused, and a run that could not verify its egress was refused too.

The engine already had everything below the HTTP layer.
`LaunchMachineRequest::with_windowed_egress` and `SandboxFacade::set_egress` are what the runner calls.

## Decision

The loopback listener serves the runner's network vocabulary, in the loopback envelope.
Every answer is `{"operation": ..., "result": {...}}`, so the members the runner answers at the top level of its body are under `result` here.
A client written against the runner's bodies reads them one level down.

### Create

`POST /v1/sandboxes` accepts an optional `network` object: a required `egress` of `denied`, `internet` or `unrestricted`, and an optional `windowed`.
The object replaces the network of `shape.capabilities`, as it does on the runner.
`windowed` is accepted only with `denied`.
The answer states the named network back in `result.network`.
The echo is the request's own words, and is honest because a launch reports success only once its network is proven ([ADR 0086](0086-launch-reports-only-a-proven-network.md)), and a host with no broker refuses a windowed launch.

`unrestricted` gives a loopback caller nothing new.
The same policy could already be stated in `shape.capabilities`, and the broker's profile decides whether it is admitted.

### Windows

- `POST /v1/sandboxes/{instance}/network/egress` opens a window.
- `DELETE /v1/sandboxes/{instance}/network/egress/{window}` closes it.
- `GET /v1/sandboxes/{instance}/network` reads the service's record.
  That record ends with the sandbox, on a stop, a destroy and a suspension.
  A suspension lets go of the identity before it seals the memory, so when it answers the service drops the record only if no create has written it since: a sandbox created meanwhile keeps its own, and the timer of its window with it.

The window table is `runner::windows::Windows`, made generic over the identity a service knows a sandbox by.
The loopback listener keeps one table for the process in `crates/soma-api/src/egress.rs`, keyed by Instance id.
The rules are the runner's:

- an open answers only after the host confirmed the rules;
- a failed open asks the host to deny before it answers;
- a window is recorded before the host is asked, so a lost answer still leaves something to close;
- a sweep asks the host to close each window when it runs out, once a second, and the window stays recorded until the host confirms;
- a close the host did not confirm stays recorded and due, and one that failed with no window on record records the deny as owed, so it is asked again all the same.

The loopback listener serves each connection on its own thread and holds no sandbox for a request, as the runner does.
An open, a close, an expiry and the deny after a restart therefore take the sandbox's turn in `egress.rs`, one at a time, around the call to the host and the change to the record.
An open does not wait for the turn: it is answered the retryable `409 egress_window_opening` while another change holds it, because it would hold a worker while it waited and then ask the same host in its turn.
A close waits, because a close refused beside an open in flight would leave that window open.
Without it a close could be answered by the host before an open and recorded after it, which leaves the host open with nothing on record.
A record that is gone when the host confirms an open, as when the sandbox was forgotten meanwhile, is treated as a failed open: the host is asked to deny before the caller is told.
The runner takes a turn of its own for the same reason, kept per sandbox id in `runner/service/egress/turn.rs`.
An open, a close and the runner's sweep each hold it from before the host is asked until the answer is recorded, and the whole change runs on one worker that carries the turn, so a caller that disconnects does not let a second change in beside the first.
The runner's sweep skips a sandbox whose turn is taken and looks at its window again once it has the turn, so it never denies a window that was opened after it listed the sandbox.
Before the runner had this turn, a sweep's deny answered after an open had recorded a new window forgot that window while the host held it open.
A runner open whose record is not of its own window once the host has opened it asks the host to deny, and records the deny as owed when the host does not confirm it.

The runner's rules changed with that turn, and these hold for the runner only.

- A window's `ttl` runs from when the open gets the sandbox's egress turn, not from when the request arrived.
- A second open or close on one sandbox waits for the first instead of running beside it.
- An open that finds no free facade answers `runtime_busy` having asked the host nothing and recorded nothing; before, it could record a window and then send a deny.
- A close refused for want of a place in the sandbox's share (ADR 0115) or of a facade marks the caller's own open window due at once, so the sweep closes it whether or not the caller asks again.
- A close that names another window than the one on record leases a facade before it answers `409 egress_window_mismatch`; the host is still not asked.
- A deny the host answers with the egress still open is a failed change: the close answers `502 egress_flip_failed`, the window stays recorded and due, and the sweep asks again.
  Before, the runner recorded such a window as closed.

### A window that ran out is not answered as open

A recorded window whose `ttl` has run out stays on record until the sweep has closed it, which is up to a second later and longer when the host does not confirm.
As first built, an open repeated in that time was answered `200` from the record, for an egress whose time was over, and the host was asked nothing.
`Windows::begin_open` now answers such a record as lapsed, whatever its window id.
The open then asks the host to deny, and records and opens a new window only once the deny is confirmed.
A deny that is not confirmed fails the open with the existing egress codes, and the window stays recorded and due.
This holds on the runner and on the loopback listener, which share the table.

The sweep closes each due window on a worker of its own, at most four at a time, each on its own facade.
A sandbox whose close held its worker for longer than one sweep interval is known to be slow for one hour from the end of that close, whether the host then confirmed the deny, failed it or timed out, and however fast it answers afterwards.
The closes of sandboxes known to be slow hold at most two of the four workers between them, and one while two closes in flight are already slow, counting those of sandboxes not known to be slow that have run for longer than an interval.
The closes of sandboxes not known to be slow hold at most three, so one worker is always left to the known ones and at least two to the others.
A window the host did not confirm is tried again no sooner than one sweep interval after its last close ended.
The window that has waited longest for a worker goes first, counted from the pass that first found it due or from the instant its retry fell due, so a retry does not wait behind windows that ran out after it.
A close that ends starts the next one waiting, so a free worker does not wait for the next interval.
A pass reads which windows are due under the same lock a close ends under, so it no longer drops the retry record of a window that a close ending beside it has just left due; before, such a window could be retried early and logged twice as not denied.
A machine host known to be slow therefore delays the other sandboxes known to be slow, each of which is still asked in its turn on the worker kept for them.
It delays a sandbox not known to be slow only when it takes a worker of that kind, which one sandbox does at most once in the hour after which its slowness is forgotten, for as long as its control call waits.
As first built, one worker served every unconfirmed window, the windows were taken in map order, and a close was due again an interval after it started, so one sandbox whose close blocked for longer than an interval was picked again ahead of every other unconfirmed window for as long as it stayed stuck.
As next built, a sandbox was forgotten as slow by a confirmed deny or one fast answer, so one that confirmed late took any worker every time, and two long closes of sandboxes not known to be slow kept every known one from being asked.

The routes are scoped like every sandbox route: another tenant reads the sandbox as absent.

Unlike the runner, the loopback routes do not consult the table to decide whether a sandbox is windowed.
The host answers that, so a sandbox the table has no record of after a restart can still be opened and closed.

### Restart

The table is memory.
At start, before the runner or the loopback listener accepts a request, the service lists the host's sandboxes, records each as owed a deny, and asks each to deny.
That closes whatever a previous process left open, and a sandbox that confirms is recorded as windowed.
A host that answers the deny and reports its egress still open has not confirmed it: the answer is treated as a failed change, here and on a close.
Doing it before a request is served means no window this process opens, on either surface, is taken for one a previous process left.
A sandbox that does not confirm stays owed and due, and the sweep keeps asking and reports it once.
The loopback listener's start waits at most 30 seconds for the answers, then warns and serves.
A service that also runs the public runner waits a second time, at most 30 seconds more, for the sandboxes the runner adopts, as the Consequences describe.
As first built, the start compared the denies it owed with a clock read before it listed them, found none due, and reported every sandbox denied before one was asked; the listeners then served, and the sweep sent the denies about a second later.
The start now reads the clock after the listing and returns only when no close is in flight and nothing is due at a clock read after that.
One sandbox that never confirms costs the whole 30 seconds at every start: a host that answers `egress_unavailable` or `egress_not_active` for it is not a host that denied it.
During that wait, and after it, an unconfirmed sandbox is asked again no sooner than one sweep interval (one second) after the previous ask ended.
A runtime that can hold no window owes no deny: one whose backend is not KVM, one that is not built for Linux x86_64, and one whose machines live in the service's own process.
There the service lists nothing, asks nothing, and does not wait.
While a sandbox is owed a deny, an open on it asks for the deny first and is refused if the host does not confirm it, a close under any window id asks for it, and `GET .../network` does not show it as a window.
`soma-api` does not start when the sweep's thread cannot be started.

A restart of `soma-netd` is another matter: it closes every window at its own start and forgets the assignments.
A window can be opened and closed after it, because the broker answers from its ledger ([ADR 0083](0083-network-ledger-retention-and-port-records.md)).
As first built every change after it was refused `egress_not_active`, which is documented as retryable, until the sandbox was relaunched.
This also holds when the operator changed the broker's profile meanwhile, except that after a change of the uplink an opened window carries no traffic until the sandbox is relaunched.
A bundle whose rules that start could not restore, and whose forwarding it switched off instead, is still refused so.

### Refusals

The codes are the runner's: `egress_not_windowed`, `egress_window_open`, `egress_window_opening`, `egress_window_mismatch`, `egress_not_active`, `egress_flip_failed` and `egress_unavailable`.
A sandbox with no running machine answers `404 machine_not_found`, the code the resize route uses.

## Consequences

- The API version is 1.18.
  The additions are a request field, a response member, three routes and new error codes, so the major is unchanged.
- `Windows::created` now keeps a window that is already recorded.
  A create replayed for a running sandbox would otherwise drop the record of an open window, and nothing would close it.
  The runner mints a new id for every create, so its behavior is unchanged.
- A create under another operation than the one on record launched a new machine in place of a lost one, and `Windows::launched` tells the two apart by the operation id of the launch receipt.
  The record then takes the network the new create named, or none, and a window on it is due at once: the next open asks the host to deny first, and the sweep closes the window within about a second.
  The window is not dropped, because an open can reach the new machine before the create is recorded.
  Such an open is closed early, which errs towards denied.
  Until the sweep has run, `GET .../network` still shows the window.
  An entry whose launch is unknown, as after a service restart, keeps its window as for a replay: a window opened on it before the machine was lost is still answered as open on the machine that replaced it, until its time runs out.
- Between the end of one `soma-api` process and the start of the next, no window is closed at its own `ttl_ms`.
  The broker holds no timer.
  The machine host holds one: every open arms a deadline of fifteen minutes in the host process, the longest `ttl_ms` a caller may state, and the host asks the broker to deny when it passes, with no request from anyone.
  So a window whose service is gone stays open for at most fifteen minutes from the broker's answer to its open, not until the service returns.
  The host's deadline is that ceiling and not the caller's own `ttl_ms`: an open does not carry its `ttl_ms` to the host, so the caller's shorter time is kept only by the close its service sends.
  Carrying it would add a field to `EgressSetRequest` or a new call, and is not done.
  The ceiling is `soma_local::MAX_EGRESS_WINDOW`, a new public constant, and a caller of `LocalRuntime::set_egress_machine` must not record a window longer than it.
  `MAX_WINDOW` in `crates/soma-api/src/runner/windows.rs` is that constant, so the service never records a window for longer than the ceiling.
  The runner has the same gap and the same bound.
- A window outlives a restart of the guest it was opened for.
  A guest that reboots gets a new machine and a new network bundle, which starts denied, and nothing tells the service, which goes on answering that the window is open.
  So the machine host opens the window again on the new bundle, with the deadline it had.
  A window that was closed while the guest restarted, or that the host was asked to close, stays closed.
  An open the broker does not confirm is denied as after any other change, and the service then still reports the window as open until it ends.
- A close does not wait for a command the sandbox is running.
  The machine host answers a close on a second socket beside its own, served by a thread that holds no machine, so a window that runs out during a command is closed when the sweep asks and not when the command ends.
  A machine host started by a build before this has no second socket and no deadline: a close for its sandbox waits behind the running command, for as long as that host runs.
  There a window that runs out during a command stays open until the command ends, and the guest protocol allows a command an hour.
  As first written, this decision named only a host that does not answer, and the service's own comments said a window is closed when it runs out.
  The second socket is named `<instance>.deny` beside the host's own, bound and unlinked under the same directory lock, and takes one request, a deny for the Instance that host holds.
  Each host of a windowed machine runs two more threads for this, one for the deadline and one for that socket; a machine that holds no window has neither.
  That socket serves one caller at a time, and gives each five seconds in all and 4096 bytes to state its request.
  The host's own socket gives a caller thirty seconds in all to state its request; both limits applied to each read before, so a caller that sent a byte now and then could hold either socket.
  A host that is killed leaves its `.deny` name behind.
  The next host of the Instance replaces the name, and a release that finds no host removes it.
  A build from before the second socket does neither, so after a rollback such a file stays until this build runs again or it is removed by hand.
  It misleads nobody: the older build does not look for it, and a connect to it is refused, which this build reads as no second socket.
- A broker that does not answer does not hold a machine host.
  Each step of an egress change, the connect, the request and the answer, is given fifty seconds; after that the change is unconfirmed, and the host goes on asking for a deny.
  That is longer than the longest the broker allows itself for one change it has begun to serve, forty-eight seconds: ten for another request on the same bundle, ten for each of the three tools a close runs, and eight to end a tool that is stuck.
  It leaves out a `Reconcile` request, which the broker serves alone for as long as it runs; nothing in this repository but the broker's tests sends one.
  It was twenty seconds before, so on a loaded host a close the broker had made could be reported as unconfirmed, and asked for again, every time.
  A deny asked for that way has the last word over the open before it, whichever of the two the broker reaches first: an egress change waits for another one on the same bundle instead of being told the bundle is not assigned, and the broker does not apply an open whose client has gone.
  A broker built before this does neither, so an open it is slow to apply can still land after the deny.
  A change that finds the bundle still worked on after ten seconds is refused with the broker's code 17, which the host reports as `EgressSetFailure::FlipFailed`, and not with code 11, which it reads as a network that is not active.
- Every other exchange with the broker is bounded too, by sixty seconds a step: a claim, an activation, a release and a dial used to wait without a limit.
  One that runs out fails as the existing `Unavailable`, or as an incomplete release that can be asked for again.
  The process that claimed a bundle is the only one that can name it, so a machine host whose release was not confirmed stays without its machine: it asks the broker again every thirty seconds and whenever a cleanup is asked of it, and leaves once the broker confirms or after ten minutes (`crates/soma-local/src/backend/kvm/host/serve/owed.rs`).
  A cleanup sent again in that time reports the network as complete or still incomplete, and nothing else as owned.
  While such a host stays, it answers for no machine and holds the Instance's name: an inspect of a sandbox whose guest had ended is unavailable instead of stopped, and the Instance cannot be launched again until the host has left.
  A launch over the record of a suspension asks that host for the release itself, and goes on once the broker confirms ([ADR 0105](0105-bounded-termination-waits-and-launch-settlement.md)).
  Every release asked again goes to the broker on a new connection, because a broker that answered early reads the old one no more ([ADR 0083](0083-network-ledger-retention-and-port-records.md)).
  A bundle owed from before a guest restart is not asked for again while the restarted machine runs, only when that machine ends, because the host then has a machine to serve.
  As first written, the host left after the first answer, so the next destroy found no host and was recorded as complete while the broker still held the bundle.
  That still happens after the ten minutes, for a host that was killed, for a launch that was refused, and for a machine that a one-shot run held in its own process: such a bundle is left to the broker, because nothing durable on the host names it.
  An exchange that did not complete ends its connection, so a late answer is never read as the answer to the next request.
  The broker may still perform a request it did not answer in time.
  In `soma-netd`, `BrokerClient::connect_within` and `EGRESS_ANSWER_CEILING` are new and public, and `BrokerClient::connect` answers `Protocol` instead of `Unreachable` for a broker whose backlog stays full.
- The machine host refuses what it could not shut afterwards.
  An open on a windowed machine whose host could not bind the second socket or start its deadline thread is refused with `EgressSetFailure::Unavailable` and the broker is asked nothing; the bind is tried again at each open.
  An open that waited on the host's own socket behind a command until its caller had hung up is refused and not performed, because that caller has already recorded the window as failed.
  An open whose answer cannot be written back to its caller is denied again by the host.
  A change of the rules that the broker did not confirm, for any reason but a machine that is not found or holds no window, is followed by a deny the host sends by itself, again every second until the broker confirms one.
  Both are implemented in `crates/soma-local/src/backend/kvm/host/window.rs` and tested there against a stand-in broker; neither has been observed on a KVM host with nftables.
- `GET .../network` answers a null `base` for a sandbox created before a restart with a network other than windowed.
  The create's echo is the proof of what a sandbox was given, and this read is not.
- When the runner and the loopback listener share a process, the platform tenant can open a window on a runner's sandbox through the loopback route.
  Each surface then holds its own record, and the runner's `network` read does not show that window.
  The loopback sweep still closes it.
- A sandbox that had not confirmed its deny when the start stopped waiting is still asked while requests are served.
  A window the public runner opens on it in that time can be closed by the loopback sweep, and the runner's record then shows a window the host no longer holds.
  It fails closed, and the start logs a warning when it happens.
- At the runner's recovery after a restart, a sandbox whose deny the host answers while still open is logged and recorded as windowed, and the runner does not ask it again by itself: the runner records a deny as owed only for an open that failed, not at recovery.
  A sandbox whose host could not be asked, because it was busy, unreachable or not active yet, is logged too and recorded as one that may be windowed: `GET .../network` answers `base` null for it, and an open asks the host.
  Only a host that answers that the sandbox is gone or holds no window makes the runner refuse an open with `egress_not_windowed`.
  Before, the runner recorded nothing for a sandbox whose host could not be asked, and refused every later open that way although the sandbox was windowed.
  Every sandbox is recorded as one that may be windowed as it is adopted, before a call can address it, and that record is what its host's answer replaces.
  The recovery normally ends before the runner serves.
  When the state store cannot be listed ten times in a row the runner serves first and recovers beside its requests, so an open can arrive before the recovery has asked that sandbox's host.
  Such an open asks the host itself: each deny of the recovery takes the sandbox's egress turn, and a sandbox with a window opened by this process is not asked to deny.
  As first built the recovery took no turn and recorded each sandbox only once its host had answered, so on that path one silent host left every sandbox after it refused `egress_not_windowed` for as long as its control call waited.
- The runner's sweep is a task of its own, started every second beside the reaper and not inside it, so a reaper pass that waits on a destroy does not delay a close, and a close does not delay an expiry.
  It closes each due window on a task and a facade of its own.
  The number of closes at a time is a share of the facade pool the runner was started with: a sixteenth of the workers, at least one and at most eight, and a quarter of those, at least one, for one tenant's sandboxes.
  The service's default of 512 workers gives eight at a time and two for one tenant, and the sentences below that name eight and two describe that pool.
  As first built on its own tasks, the sweep took eight and two whatever the pool's size, so in a pool of eight workers or fewer the unanswering hosts of four tenants, or of two in a pool of four, held every facade and each request on both listeners was answered busy.
  A window the host did not confirm is tried again by a later sweep, after every window that has waited longer and before every window found due later.
  A window waits from the sweep that first found it due, and an unconfirmed one from one sweep interval after its last close ended, which is the order the loopback listener's sweep uses.
  Before, every window never tried went first, so on a pool with one close at a time a steady stream of new ones could hold back an unconfirmed close until the machine host's own deadline.
  A close that ends with its window shut starts the next one waiting, so a tenant with many windows due does not wait a second for every two.
  One machine host that does not answer therefore delays no other sandbox's window, where its tenant has a second close.
  Two of one tenant delay that tenant's other windows for as long as their control calls wait, and no other tenant's.
  Other tenants' windows wait only while all eight closes are held, which takes unanswering hosts of at least four tenants at once; a window that becomes due then is closed by the first sweep after one of the eight has ended.
  The sweep's closes take no tenant's admission place, so up to a sixteenth of the pool, and never more than eight facades, can be held by them beside the shares ADR 0115 describes.
  In a pool of sixteen workers or more, one tenant's shares and the sweep together leave at least a sixteenth of the workers to other tenants' requests.
  A pool of fewer than 128 workers has one close for a tenant, so one unanswering host delays that tenant's other windows for as long as its control call waits.
  A pool of fewer than 32 workers has one close in all: one unanswering host delays every other window on the runner that long, the windows found due by then are closed before that host is asked again, and each further host that does not answer adds as much.
  That is the cost of not giving the sweep more of a small pool, and it is a later deny of windows that have run out, never an earlier answer.
  In a pool of one worker the one close is the whole pool while its host is silent, as any single request is.
  The loopback listener's sweep is bounded apart from this, by the four workers described under Consequences, whatever the pool's size.
  As first built, the sweep ran inside the reaper and asked one sandbox at a time, so one machine host that did not answer delayed every window listed after it, and every expiry and suspension, by as long as its control call waited.
  As first built, the recovery after a restart asked one sandbox at a time as well, and the public listener opened only when every host had answered or its control call had given up.
  Its asks now take the places the sweep's closes take, and the start waits at most 30 seconds for all of them together; the rest are asked while the runner serves, each once.
  In a pool of fewer than thirty-two facades one recovered host that does not answer therefore holds back every other window's close, as one silent close does.
  Several of them do not hold it back one after the other: the place a recovered host gives back goes to the windows that have run out by then, and only what they leave goes to the next recovered host.
  A close that failed hands its place first to a window no close has failed for yet and then to the next recovered host, so a window that will not close does not keep the recovery from the rest.
  As first built with those places, a recovered host and a failed close handed theirs to the next recovered host, so a window could stay open past its time until every silent host of the recovery had been asked.
  A service that also serves the public runner makes the loopback listener's denies first, so its start may take 30 seconds for each.
- The library surface of `soma_api::egress` changed with the restart fix: the free functions `recover` and `close_expired`, which only tests called, are removed, `Sweep::pass` is public, and `failure::Answering` and `failure::IN_PROGRESS_SINCE` are new (ADR 0091).
  `SandboxFacade::holds_egress_windows` is a new trait method whose default answers `true`, and `LocalRuntime::holds_egress_windows` is new in `soma-local`; existing implementors compile unchanged.
  `failure::named_codes_known` is new and public: it says whether the request being answered states 1.18 or later, and `failure::IN_PROGRESS_SINCE` now stands for the capture codes of ADR 0093 and `turn_busy` on the ending routes of ADR 0115 as well as for `operation_in_progress`.
  On the runner, `Runner::reap` no longer closes windows, `Runner::sweep_windows` does, and an embedder that drove `reap` alone to close windows must call both.
  The runner's `Sandboxes::recover` takes a fourth argument, a closure run under the table's lock as the sandbox is adopted, and returns whether it was adopted.
- Against `main`, the loopback listener's wait at the start of a hosted KVM runtime is new: `main` asked for no deny on that listener's behalf.
  With a runner configured, `main` did not start at once either: it asked its recovered sandboxes one after the other before it opened the public listener, without a limit on the whole.
- A stuck close holds a facade from the request pool for as long as the control call waits.
  At most four closes hold one at a time: at most two of sandboxes known to be slow, and at most three of the others.
- The sweep cannot tell a host that will not answer from one that will until it has asked.
  Three sandboxes not known to be slow whose hosts do not answer hold all three of their workers until their control calls give up, and every other due window of a sandbox not known to be slow waits that long, whichever tenant it belongs to.
  A sandbox is not known to be slow when it is asked for the first time, after a restart of this service, and again one hour after its last slow close ended.
  A caller that keeps producing such sandboxes, or holds enough of them to take those turns one after another, keeps producing that wait: the bound is one such turn for each sandbox in an hour, not a bound on the wait.
- A sandbox known to be slow shares one or two workers with every other one, of any tenant.
  Its close waits for the closes ahead of it there, each for as long as a control call waits, including when its own host has answered fast ever since its one slow close.
- The sweep starts at most four closes at a time, so more windows running out than the workers can close are closed late, the longest waiting first.
- The MIOSA control plane's client for these three routes reads `window_id`, `egress`, `closed`, `base` and `current` at the top level of the body, as the runner answers them.
  Against this listener it reads them as absent: an open is reported as invalid while the window is open until its time runs out, and a read never shows a `base`.
  The client must read them under `result`, as its create path already does for `result.network`.
  Until it does, the feature this decision was made for does not work end to end, and that change is outside this repository.
- A per-destination allowlist is not part of this decision.
  The broker admits three egress classes, and a rule set enforced on the host needs a new intent, a new ruleset and a run on a host with nftables.
  It is listed in `README-pending-decisions.md`.

## Evidence

`crates/soma-api/tests/network.rs` drives the create and the three routes through the HTTP parser, the router and the handler against a stand-in for the host.
It covers the echo, an open the host confirmed, a repeated open, a second window, a close under another id, an open the host did not confirm, an open whose record went while the host was asked, a close the host answered while still open, another tenant, and a sandbox with no bundle.
`crates/soma-api/tests/egress_sweep.rs` builds the sweep as `main` does, on a pool of one facade that plays the host, and drives `Sweep::recover` and `Sweep::pass`.
It covers a start that answers only after the sandbox confirmed its deny, a start that reports a sandbox that did not answer and a sweep that keeps asking it, a host that answers the deny while still open, and a window that ran out with a first close that fails.
It also covers a runtime that holds no window, where the start asks nothing and does not wait.
`crates/soma-api/tests/egress_unanswering_host.rs` builds the sweep on a pool of several facades that reach one stand-in host of several sandboxes.
`an_unanswering_host_does_not_hold_another_sandboxes_unconfirmed_close` and `slow_hosts_take_turns_and_leave_workers_free` cover the workers and the order of retries, and both failed against the sweep as first built.
`crates/soma-api/tests/egress_slow_lane.rs` covers the split of the workers on the same stand-in host.
`a_sandbox_that_confirmed_late_is_closed_in_the_slow_lane_from_then_on` and `long_first_closes_do_not_keep_a_known_slow_sandbox_from_its_retry` both failed against the sweep as next built.
`a_retry_goes_ahead_of_the_windows_that_ran_out_after_it_fell_due` covers the order; it passed against the sweep as next built, where the sandboxes it uses were not held to two workers, and fails when the order is changed.
That a sandbox is forgotten as slow after one hour is not tested.
In `a_window_that_runs_out_during_a_command_is_asked_for_and_stays_on_record_until_answered` the command, once it runs, is what makes the stand-in host silent for its sandbox, and the test waits for the command to run before it drives the sweep.
The sweep asks for the deny at the window's time on a facade the test checks is not the command's, the network read keeps reporting the window while that deny is unanswered, and the deny the host answers once the command ends is what ends the record.
That test proves what this service does about a silent host, and nothing about when a real machine host answers.
`a_runtime_that_keeps_its_machines_in_process_holds_no_egress_window` in `crates/soma-api/tests/local_holds.rs` drives the real local facade for that answer; the answer of a hosted KVM runtime is not tested, because one cannot be opened without `/dev/kvm`.
The runner's sweep is driven against a fake host whose answer to one sandbox can be withheld, in `crates/soma-api/src/runner/service/egress_flow_tests/sweep.rs`: `a_host_that_does_not_answer_delays_no_other_sandboxes_close_and_no_reaper_pass`, `one_tenants_silent_hosts_hold_two_closers_and_another_tenants_window_still_closes` and `a_window_the_host_did_not_confirm_waits_its_turn_and_no_longer`.
`silent_hosts_of_two_tenants_leave_a_small_pool_its_facades_for_requests` runs the sweep on a real pool of four facades with the bounds the service gives a pool that size, and failed while the sweep took eight closes whatever the pool.
`the_window_sweep_and_one_tenant_leave_a_sixteenth_of_the_pool` in `crates/soma-api/src/admission/turns.rs` checks the arithmetic for every pool size up to 1024.
Those prove the order and the bounds of the runner's asking, and nothing about when a real machine host answers.
The runner's flow is driven through `Runner::handle` against a fake host in `crates/soma-api/src/runner/service/egress_flow_tests`: `an_open_repeated_after_the_window_ran_out_denies_then_opens_anew`, `a_lapsed_window_the_host_does_not_shut_is_not_reopened`, `a_sweep_beside_an_open_of_a_lapsed_window_does_not_wipe_the_new_one` and `an_open_whose_record_went_meanwhile_is_denied_again_and_owed_to_the_sweep`.
What a recovery records is covered in `recovered.rs` beside them: `a_sandbox_whose_host_could_not_be_asked_can_still_be_opened`, `a_sandbox_whose_host_says_it_is_not_windowed_is_refused_and_owed_nothing` and `an_open_behind_a_silent_host_is_answered_and_not_shut_by_the_recovery`.
`a_window_that_ran_out_is_closed_before_the_next_recovered_host_is_asked` covers the order of the closes and the recovery's asks on a pool with one close at a time.
On the loopback listener `an_open_sent_while_the_host_is_asked_for_another_is_told_to_ask_again` covers an open that finds the sandbox's turn taken; no test covers a close that waits for it.
More than one sandbox closing at once is covered by `egress_unanswering_host.rs` and `egress_slow_lane.rs` only, against the stand-in host.
The machine host's side is covered in `crates/soma-local/src/backend/kvm/host/tests/window.rs`, through the client call `host::set_egress` and the real threads of the second socket and the deadline, against a closure that stands in for the broker and a host socket that is bound and never accepted from: `a_close_is_answered_while_the_host_serves_a_command`, `a_window_nobody_closes_is_shut_at_the_hosts_deadline`, `a_change_the_broker_did_not_confirm_is_denied_by_the_host`, `an_open_whose_caller_stopped_waiting_leaves_the_egress_denied` and `a_host_with_no_door_opens_nothing`.
`a_close_for_a_host_without_a_door_goes_to_the_hosts_socket` covers the path a close takes to a host of an earlier build.
`a_caller_that_does_not_finish_its_request_is_not_waited_for` beside them covers a caller that stalls on the second socket.
`a_window_the_door_shut_is_reported_shut_by_the_next_request` and `a_restarted_machine_is_denied_by_its_own_bundle_and_owes_nothing_for_the_last` in `settle.rs` cover what the host's own requests read after the second socket denied, and what a guest restart carries over, against a stand-in that speaks the broker's protocol.
`a_restarted_machine_gets_the_window_back_for_the_time_it_had_left` beside them covers the window that opens again and the close that comes in between; no guest was restarted in it.
In `crates/soma-netd`, `a_broker_that_never_answers_ends_the_exchange_and_the_connection`, `an_open_whose_client_is_gone_is_not_applied` and `a_change_waits_for_the_one_being_applied_and_is_never_told_not_assigned` cover the client's limits and the order of two changes; no ruleset was applied in them.
That the host waits longer than the broker's own ceiling is checked when it compiles, and no real close was timed.
The wiring of those threads into the host's serve loop needs a launched machine and was checked by compiling and reading only.
`a_release_the_broker_did_not_confirm_is_asked_for_again` and `a_destroy_sent_again_finds_the_host_until_the_broker_confirms_the_release` cover a repeated release on a new connection, and `a_host_nobody_asks_settles_by_itself_or_gives_up` the host's own repeat and its exit, with shorter times, each against a stand-in broker.
`a_named_network_replaces_the_network_of_the_shape` in `crates/soma-api/src/wire/tests.rs` compares the launch a named network builds with the launch the same capability builds.
Nothing was run against a real broker or on KVM, so the rules in force on a host were not observed.
