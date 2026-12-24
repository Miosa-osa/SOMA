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
Doing it before a request is served means no window this process opens, on either surface, is taken for one a previous process left.
A sandbox that does not confirm stays owed and due, and the sweep keeps asking and reports it once.
The start waits at most 30 seconds for the answers, then warns and serves.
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
It covers the echo, an open the host confirmed, a repeated open, a second window, a close under another id, an open the host did not confirm, an open whose record went while the host was asked, an expired window, another tenant, a sandbox with no bundle, and the deny after a restart with a first answer that fails.
The turn, the workers of the sweep and the wait at start are not covered by a test: the stand-in serves one sandbox on one thread.
`a_named_network_replaces_the_network_of_the_shape` in `crates/soma-api/src/wire/tests.rs` compares the launch a named network builds with the launch the same capability builds.
Nothing was run against a real broker or on KVM, so the rules in force on a host were not observed.
