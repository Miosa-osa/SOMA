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
- A close refused for want of a place in the sandbox's share (ADR 0079) or of a facade marks the caller's own open window due at once, so the sweep closes it whether or not the caller asks again.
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
The start waits at most 30 seconds for the answers, then warns and serves.
As first built, the start compared the denies it owed with a clock read before it listed them, found none due, and reported every sandbox denied before one was asked; the listeners then served, and the sweep sent the denies about a second later.
The start now reads the clock after the listing and returns only when no close is in flight and nothing is due at a clock read after that.
One sandbox that never confirms costs the whole 30 seconds at every start: a host that answers `egress_unavailable` or `egress_not_active` for it is not a host that denied it.
During that wait, and after it, an unconfirmed sandbox is asked again no sooner than one sweep interval (one second) after the previous ask ended.
A runtime that can hold no window owes no deny: one whose backend is not KVM, one that is not built for Linux x86_64, and one whose machines live in the service's own process.
There the service lists nothing, asks nothing, and does not wait.
While a sandbox is owed a deny, an open on it asks for the deny first and is refused if the host does not confirm it, a close under any window id asks for it, and `GET .../network` does not show it as a window.
`soma-api` does not start when the sweep's thread cannot be started.

### Refusals

The codes are the runner's: `egress_not_windowed`, `egress_window_open`, `egress_window_opening`, `egress_window_mismatch`, `egress_not_active`, `egress_flip_failed` and `egress_unavailable`.
A sandbox with no running machine answers `404 machine_not_found`, the code the resize route uses.

## Consequences

- The API version is 1.16.
  The additions are a request field, a response member, three routes and new error codes, so the major is unchanged.
- `Windows::created` now keeps a window that is already recorded.
  A create replayed for a running sandbox would otherwise drop the record of an open window, and nothing would close it.
  The runner mints a new id for every create, so its behavior is unchanged.
- Between the end of one `soma-api` process and the start of the next, no window is closed at its own `ttl_ms`.
  The broker holds no timer.
  The machine host holds one: every open arms a deadline of fifteen minutes in the host process, the longest `ttl_ms` a caller may state, and the host asks the broker to deny when it passes, with no request from anyone.
  So a window whose service is gone stays open for at most fifteen minutes from the broker's answer to its open, not until the service returns.
  The host's deadline is that ceiling and not the caller's own `ttl_ms`: an open does not carry its `ttl_ms` to the host, so the caller's shorter time is kept only by the close its service sends.
  Carrying it would add a field to `EgressSetRequest` or a new call, and is not done.
  The ceiling is `soma_local::MAX_EGRESS_WINDOW`, a new public constant, and a caller of `LocalRuntime::set_egress_machine` must not record a window longer than it.
  `soma-api` states the same fifteen minutes a second time, as `MAX_WINDOW` in `crates/soma-api/src/runner/windows.rs`, and nothing ties the two: if that one were raised alone the host would close first, which fails closed, while the service still reported the window as open.
  The runner has the same gap and the same bound.
  The module comment of `crates/soma-api/src/egress.rs` still says that nothing closes a window in that gap and that the host holds no timer; it is out of date and this record is what holds.
- A close does not wait for a command the sandbox is running.
  The machine host answers a close on a second socket beside its own, served by a thread that holds no machine, so a window that runs out during a command is closed when the sweep asks and not when the command ends.
  A machine host started by a build before this has no second socket and no deadline: a close for its sandbox waits behind the running command, for as long as that host runs.
  There a window that runs out during a command stays open until the command ends, and a command may be allowed a day.
  As first written, this decision named only a host that does not answer, and the service's own comments said a window is closed when it runs out.
  The second socket is named `<instance>.deny` beside the host's own, bound and unlinked under the same directory lock, and takes one request, a deny for the Instance that host holds.
  Each host of a windowed machine runs two more threads for this, one for the deadline and one for that socket; a machine that holds no window has neither.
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
- At the runner's recovery after a restart, a sandbox whose deny the host answers while still open is logged and recorded as windowed, and nothing asks it again: the runner records a deny as owed only for an open that failed, not at recovery.
  That recovery also runs without the egress turn, before the runner serves.
- The runner's sweep is a task of its own, started every second beside the reaper and not inside it, so a reaper pass that waits on a destroy does not delay a close, and a close does not delay an expiry.
  It closes each due window on a task and a facade of its own.
  The number of closes at a time is a share of the facade pool the runner was started with: a sixteenth of the workers, at least one and at most eight, and a quarter of those, at least one, for one tenant's sandboxes.
  The service's default of 512 workers gives eight at a time and two for one tenant, and the sentences below that name eight and two describe that pool.
  As first built on its own tasks, the sweep took eight and two whatever the pool's size, so in a pool of eight workers or fewer the unanswering hosts of four tenants, or of two in a pool of four, held every facade and each request on both listeners was answered busy.
  A window the host did not confirm is tried again by a later sweep, after the windows never tried and after the unconfirmed ones whose last close ended longer ago.
  A close that ends with its window shut starts the next one waiting, so a tenant with many windows due does not wait a second for every two.
  One machine host that does not answer therefore delays no other sandbox's window, where its tenant has a second close.
  Two of one tenant delay that tenant's other windows for as long as their control calls wait, and no other tenant's.
  Other tenants' windows wait only while all eight closes are held, which takes unanswering hosts of at least four tenants at once; a window that becomes due then is closed by the first sweep after one of the eight has ended.
  The sweep's closes take no tenant's admission place, so up to a sixteenth of the pool, and never more than eight facades, can be held by them beside the shares ADR 0079 describes.
  In a pool of sixteen workers or more, one tenant's shares and the sweep together leave at least a sixteenth of the workers to other tenants' requests.
  A pool of fewer than 128 workers has one close for a tenant, so one unanswering host delays that tenant's other windows for as long as its control call waits.
  A pool of fewer than 32 workers has one close in all: one unanswering host delays every other window on the runner that long, the windows never tried are closed before that host is asked again, and each further host that does not answer adds as much.
  That is the cost of not giving the sweep more of a small pool, and it is a later deny of windows that have run out, never an earlier answer.
  In a pool of one worker the one close is the whole pool while its host is silent, as any single request is.
  The loopback listener's sweep is bounded apart from this, by the four workers described under Consequences, whatever the pool's size.
  As first built, the sweep ran inside the reaper and asked one sandbox at a time, so one machine host that did not answer delayed every window listed after it, and every expiry and suspension, by as long as its control call waited.
  The recovery after a restart still asks one sandbox at a time and waits for each answer.
- The library surface of `soma_api::egress` changed with the restart fix: the free functions `recover` and `close_expired`, which only tests called, are removed, `Sweep::pass` is public, and `failure::Answering` and `failure::IN_PROGRESS_SINCE` are new (ADR 0091).
  `SandboxFacade::holds_egress_windows` is a new trait method whose default answers `true`, and `LocalRuntime::holds_egress_windows` is new in `soma-local`; existing implementors compile unchanged.
  `failure::named_codes_known` is new and public: it says whether the request being answered states 1.16 or later, and `failure::IN_PROGRESS_SINCE` now stands for the capture codes of ADR 0093 and `turn_busy` on the ending routes of ADR 0079 as well as for `operation_in_progress`.
  On the runner, `Runner::reap` no longer closes windows, `Runner::sweep_windows` does, and an embedder that drove `reap` alone to close windows must call both.
- Against `main`, the start of the service on a hosted KVM runtime is new work: `main` started at once, and this build waits for the denies as the Restart section describes.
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
The runner's sweep is driven against a fake host whose answer to one sandbox can be withheld, in `crates/soma-api/src/runner/service/egress_flow_tests/sweep.rs`: `a_host_that_does_not_answer_delays_no_other_sandboxes_close_and_no_reaper_pass`, `one_tenants_silent_hosts_hold_two_closers_and_another_tenants_window_still_closes` and `a_window_the_host_did_not_confirm_waits_behind_the_ones_never_tried`.
`silent_hosts_of_two_tenants_leave_a_small_pool_its_facades_for_requests` runs the sweep on a real pool of four facades with the bounds the service gives a pool that size, and failed while the sweep took eight closes whatever the pool.
`the_window_sweep_and_one_tenant_leave_a_sixteenth_of_the_pool` in `crates/soma-api/src/admission/turns.rs` checks the arithmetic for every pool size up to 1024.
Those prove the order and the bounds of the runner's asking, and nothing about when a real machine host answers.
The runner's flow is driven through `Runner::handle` against a fake host in `crates/soma-api/src/runner/service/egress_flow_tests`: `an_open_repeated_after_the_window_ran_out_denies_then_opens_anew`, `a_lapsed_window_the_host_does_not_shut_is_not_reopened`, `a_sweep_beside_an_open_of_a_lapsed_window_does_not_wipe_the_new_one` and `an_open_whose_record_went_meanwhile_is_denied_again_and_owed_to_the_sweep`.
On the loopback listener the sandbox's turn in `egress.rs` is not covered by a test.
More than one sandbox closing at once is covered by `egress_unanswering_host.rs` and `egress_slow_lane.rs` only, against the stand-in host.
The machine host's side is covered in `crates/soma-local/src/backend/kvm/host/tests/window.rs`, through the client call `host::set_egress` and the real threads of the second socket and the deadline, against a closure that stands in for the broker and a host socket that is bound and never accepted from: `a_close_is_answered_while_the_host_serves_a_command`, `a_window_nobody_closes_is_shut_at_the_hosts_deadline`, `a_change_the_broker_did_not_confirm_is_denied_by_the_host`, `an_open_whose_caller_stopped_waiting_leaves_the_egress_denied` and `a_host_with_no_door_opens_nothing`.
`a_close_for_a_host_without_a_door_goes_to_the_hosts_socket` covers the path a close takes to a host of an earlier build.
The wiring of those threads into the host's serve loop needs a launched machine and was checked by compiling and reading only.
`a_named_network_replaces_the_network_of_the_shape` in `crates/soma-api/src/wire/tests.rs` compares the launch a named network builds with the launch the same capability builds.
Nothing was run against a real broker or on KVM, so the rules in force on a host were not observed.
