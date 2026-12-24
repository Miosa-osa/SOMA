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
- a sweep closes each window when it runs out, once a second;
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
A window the host did not confirm is tried again after the windows not yet tried, on one worker.
A machine host that does not answer therefore delays its own window and not another sandbox's.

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
During that wait, and after it, an unconfirmed sandbox is asked again no sooner than one sweep interval (one second) after the previous ask was started.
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
- Between the end of one `soma-api` process and the start of the next, nothing closes an open window.
  The broker holds no timer.
  The runner has the same gap.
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
- The runner's sweep asks one sandbox at a time and waits for each answer, so a machine host that does not answer delays the windows listed after it.
- The library surface of `soma_api::egress` changed with the restart fix: the free functions `recover` and `close_expired`, which only tests called, are removed, `Sweep::pass` is public, and `failure::Answering` and `failure::IN_PROGRESS_SINCE` are new (ADR 0091).
  `SandboxFacade::holds_egress_windows` is a new trait method whose default answers `true`, and `LocalRuntime::holds_egress_windows` is new in `soma-local`; existing implementors compile unchanged.
- Against `main`, the start of the service on a hosted KVM runtime is new work: `main` started at once, and this build waits for the denies as the Restart section describes.
- A stuck close holds a facade from the request pool for as long as the control call waits.
  At most four closes hold one at a time, and at most one of them is a retry.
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
`a_runtime_that_keeps_its_machines_in_process_holds_no_egress_window` in `crates/soma-api/tests/local_holds.rs` drives the real local facade for that answer; the answer of a hosted KVM runtime is not tested, because one cannot be opened without `/dev/kvm`.
The runner's flow is driven through `Runner::handle` against a fake host in `crates/soma-api/src/runner/service/egress_flow_tests`: `an_open_repeated_after_the_window_ran_out_denies_then_opens_anew`, `a_lapsed_window_the_host_does_not_shut_is_not_reopened`, `a_sweep_beside_an_open_of_a_lapsed_window_does_not_wipe_the_new_one` and `an_open_whose_record_went_meanwhile_is_denied_again_and_owed_to_the_sweep`.
On the loopback listener the turn and more than one sandbox closing at once are not covered by a test: the stand-in serves one sandbox on a pool of one.
`a_named_network_replaces_the_network_of_the_shape` in `crates/soma-api/src/wire/tests.rs` compares the launch a named network builds with the launch the same capability builds.
Nothing was run against a real broker or on KVM, so the rules in force on a host were not observed.
