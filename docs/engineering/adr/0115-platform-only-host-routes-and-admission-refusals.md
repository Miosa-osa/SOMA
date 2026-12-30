# 0115 - Platform-only host routes and admission refusals

Status: Proposed

## Context

Three loopback routes read or change what every tenant on a host shares, and answered any identified caller.
`GET /v1/capacity` reports the whole host's load and names sandboxes no tenant owns.
`POST /v1/prepared/prune` releases prepared Generations for every tenant, and `PUT /v1/prewarm` replaces every tenant's warm pool.
Their siblings `GET /v1/prepared` and `POST /v1/prepared/generations` already answered the platform tenant only.

Commands, filesystem calls and terminal calls wait for one turn at their sandbox while they hold a pooled facade.
Enough of them at one busy sandbox held every facade, so one tenant could make the host refuse every other one.
Nothing bounded the connections the service held, or the total time a slow client took to send a request.

Autosize answered `404 machine_not_found` for a running sandbox it could not reach, and accepted a range for a machine that can never be resized.

## Decision

The three host-wide routes answer the `soma-platform` tenant only, and any other identified caller receives `403 platform_only`.
`GET /v1/prewarm` stays open to every identified caller.
Its answer is not scoped to the caller: every tenant reads the same host-wide document.
It states the host's memory budget and what is committed of it, every target with its image reference, Generation and memory, how many machines are prepared for it, how many launches claimed one and how many found none, and under `uncovered_demand` the image reference and memory of launches that no target covered.
Those counts come from the launches of every tenant.
This is a known limit that waits for a decision: whether the read becomes platform-only as its write is, or answers a tenant with a reduced document.
`README-pending-decisions.md` lists it.

The service refuses work it cannot admit instead of letting it hold the pool:

- One sandbox may have an eighth of the workers in flight on commands, files and terminals, or four when that is more, and always leaves one worker to the others unless the pool has only one.
  The next request receives `429 sandbox_busy`.
  A read of one sandbox, a pause, a resume, a checkpoint, an egress open or close and the dial of a tunnel are counted with them.
  None of those takes the sandbox's turn, but each asks the machine host, which answers one request at a time, so behind a running command each holds a worker for as long as a file call does.
  As first written, this decision counted none of them, on the listener or on the runner, so one long command and enough pauses behind it held every worker.
  A read and a change of a sandbox's size (`GET` and `PATCH .../resources`) and of its automatic sizing (`GET` and `PUT .../autosize`) ask the machine host as well and are counted with them, on the listener and, for the size, on the runner.
  A volume attach, detach and destroy are counted at the sandbox their body names, and a volume read at the volume, because an attach or a detach may ask the machine host and all four ask the host daemon, which answers none of them while it repairs a volume.
  An earlier revision of this decision counted neither the sizes nor the volumes and did not say so: one key repeating a read of the size of a busy sandbox could hold every worker.
  `http/server/admit.rs` lists every route with no default arm, so a new route does not compile until it says what it is counted as.
  That the machine host makes them wait was read from the code and is not backed by a `/dev/kvm` run.
- One tenant may have three quarters of the workers in flight on those routes, beyond which it receives `503 runtime_busy`.
  The platform acts for every tenant, so only the per-sandbox bound applies to it.
- A stop, a suspension and a destroy are not counted with the commands, files and terminals they end, so each reaches a sandbox that has its share of those waiting.
  They are bounded on their own, because each waits for its sandbox on a worker.
  Two stops or suspensions may wait at one sandbox, and two destroys beside them, so stops waiting behind a command never keep a destroy out.
  One tenant may have a sixteenth of the workers, and at least one, waiting on stops and suspensions, and as much again on destroys.
  The next request receives `429 sandbox_busy` or `503 runtime_busy`, as a command does.
- A filesystem call that waits for its turn is given up when its caller has gone away, and is never sent.
  Nobody reads its answer, and as first built a save that its caller had given up on, and had made again, landed on the newer one when a long command ended.
  The engine asks about ten times a second while it waits for the Instance turn, and so does the client of the KVM machine host while it waits for that host, through `soma::FileCaller`, which a request names with `FileMachineRequest::asked_by`.
  A backend is handed the same through `soma::FileRequest::caller`, and one that does not wait need not ask.
  The call ends as `MachineBusy`, which every caller already reads as a call that did nothing.
  The loopback listener looks whether its client has ended the connection.
  A client that ended only its sending side cannot be told from one that left, so it is taken for gone, but only while its call waits: a call that is served at once is never looked at.
  The runner gives each request a mark that ends with it, because its transport drops a request whose client is gone.
  `hyper` does that for HTTP/1.1 and HTTP/2, and over HTTP/3 the runner drops the request itself when the client stops the answer or its connection ends.
  A client that resets only its own side of an HTTP/3 stream, after it has sent the whole request, still takes the answer and is not gone.
  As first written, a request over HTTP/3 ran to its end without its client, so an old save could still land there.
  A runner call that is several guest operations is also given up between two of them, so a write or an upload never publishes for a client that left, and its temporary file is removed all the same.
  An append in place that has begun runs to its end, because part of one is worse than the whole.
  A call that was sent is not taken back, and one whose caller leaves in the moment it is sent is carried out.
  A call through the command line ends with its process while it waits, and one through the MCP server is not given up when its client cancels it.
  Terminal calls are not given up this way.
  Commands were not either, as first written; [ADR 0118](0118-waiting-requests-that-end-and-answers-that-say-what-happened.md) replaces that: one that still waits is given up, and one that has started runs to its end.
- A stop, a suspension or a destroy waits at most 30 seconds for another operation to let go of its sandbox, and then receives `429 turn_busy` when its request states API 1.18 or later.
  A request that states an earlier version, or none, receives the retryable `500 state_store_failure` that the same conflict answered before.
  A stop that gave up changed nothing.
  A suspension that gave up ended nothing, but the service had already asked for the sandbox's starting memory, and a guest that does not take the memory back is left with less ([ADR 0108](0108-local-suspension-custody-sealed-checkpoints-and-the-docker-contract.md)).
  A suspension first asks the machine host for the sandbox's size, which behind a running command waits up to two minutes more than that, on the place it holds as a stop.
  A destroy is answered this way only once the record says the sandbox is ending: a running machine is recorded as being destroyed, so no new command starts, and a launch still in flight is marked, so it rolls back instead of publishing (ADR 0105).
  A suspended sandbox whose release is still owed has ended already, and its record is left as it is.
  The same destroy sent again finishes it.
  A destroy that gave up over a sandbox with no record is answered `404 machine_not_found`, and over one that had already ended as it would have been without the wait.
  As first written, this decision counted none of the three and bounded none of their waits, so a stop held a worker for as long as the command ahead of it ran, and enough stops at one busy sandbox held every worker.
- The runner leases its facades from the same pool, so its destroy, and the destroy its reaper sends for an expired sandbox, wait at most the same 30 seconds.
  A runner destroy that gave up is answered `409 SANDBOX_BUSY`, the retryable answer it already gives a destroy sent while a command runs, and is journaled with status 409.
  The sandbox stays recorded and is still counted as live, because it still holds its machine.
  The engine answers this way only once the record says the sandbox is ending, so a command sent to it is refused until a destroy sent again, or a later sweep of the reaper, ends it.
  A runner destroy that gave up over a sandbox the store has no record of, or one that had already ended, is answered `200` as destroyed, because the engine answers those from the record and no longer as a conflict (ADR 0105).
  A create the runner had answered before its machine was up is waited for by the runner before it destroys, as before.
  As first built, the runner answered `503 SANDBOX_DESTROY_OUTCOME_UNKNOWN` with the reason `state_store_failure`.
- The public runner counts its own calls against the same shares, because it leases from the same workers.
  Its commands and command streams, every `fs` and `files` call, its read of one sandbox, its pause, resume and checkpoint, its egress open and close, the dial of its tunnels, and the `filesystem`, `terminal`, `resources` and `stop` calls it forwards each take a place before any worker is leased.
  A tenant on the runner is the tenant of the key that made the call.
  A call beyond its sandbox's share is answered `429 SANDBOX_BUSY` with `retry_after_ms` 200, and one beyond its tenant's share `429 TENANT_BUSY` with `retry_after_ms` 1000.
  `TENANT_BUSY` is a new runner error code.
  [ADR 0112](0112-runner-streams-journal-feed-and-intake-bounds.md) also answers it for a tenant's unread answers, there on a create with a `run` block, a fork and a restore too.
  A create with a `run` block takes one of its tenant's places beside its place for a create, before a sandbox is reserved, because it holds a worker until its command has ended.
  Refused, it is answered the same `429 TENANT_BUSY` and nothing is created.
  Its place for a create is given back once its machine is up, so commands that run do not keep other tenants from creating.
  As first built, such a create was counted among the creates only and kept that place until its command had ended, so one tenant's could hold every worker, and every place for a create, for as long as its commands ran.
  A destroy a caller sends to the runner takes one of its tenant's places for destroys, as the loopback listener's does, after the runner has claimed the sandbox and before any worker is leased.
  Refused, it is answered `429 TENANT_BUSY`, journaled with status 429, and the sandbox is given back as it was for the destroy sent again.
  The place is held until the worker the destroy leased is back in the pool, which can be after the request has gone.
  The destroy the reaper sends for an expired or suspended sandbox takes no place: it is the runner's own work, bounded as said below.
  As first built, a runner destroy took no place, so the bound on one tenant's destroys held on the loopback listener and not on the runner.
  `runner::spawn` takes the admission the loopback listener counts against as a third argument, and `runner::spawn_on` is removed, so there is no other way to start a runner and a service cannot start one with a backend that counts against bounds of its own.
  A program that embeds the runner must pass the `CreateAdmission` its listener uses; nothing stops it from building a second one and passing that, and no test starts the service binary to check which it passes.
  `soma_api::admission::WindowClosers`, `TurnAdmission::window_closers` and `Backend::window_closers` are new public items that carry the sweep's bounds.
  It is not `runtime_busy`, which tells a client to try another runner at once, because the sandbox lives on this one.
  A place is held by the call on the worker and not by the request, so it stays taken until the call has ended even when its caller has gone.
  The runner's reaper and its egress sweep take no place: they are the runner's own work.
  The reaper holds a thirty-second of the pool, at least one worker and at most eight, and at most a quarter of those, or one, for one tenant's sandboxes.
  In the default pool that is eight and two, so one tenant's slow endings delay no other tenant's sandboxes, and in a pool of fewer than 64 workers it is one, where a slow ending still delays every other.
  As first built the reaper ended one sandbox at a time in every pool, so one that did not end held up the expiry of every tenant's for up to two and a half minutes.
  The sweep holds as many as the closes it may run at once, a sixteenth of the pool, at least one and at most eight (ADR 0096).
  As this decision first described the sweep, it ran inside the reaper and held one worker.
  A restore and a fork on the runner are bounded by the create limit and by no tenant's share.
  A create, a restore and a fork hold their place in that limit until the launch has ended and its worker is back in the pool, also when the runner answered the create early or the client went away.
  Before, the place belonged to the request, so either freed it while the launch ran on, and creates sent with `wait_ready` false were not bounded by the limit once answered.
  As first written, this decision bounded none of the runner's calls: a tenant with one long command and enough file reads behind it held every worker, and the reaper and the egress sweep were refused with the other tenants.
  The service hands the runner its listener's bounds through `Backend::sharing(&CreateAdmission)`, which replaces `Backend::with_terminal_waits` in the library; a runner built with `Backend::new` alone keeps bounds of its own, sized for the default pool.
- A restore and a resume from a suspension start a machine, so they count toward the concurrent create limit.
- A connection beyond the connection limit receives `503 connection_limit`.
- A request whose head or body takes longer than 60 seconds in all to arrive receives `408 request_timeout`.

All of these refusals are retryable.

Autosize answers `503 resize_unavailable`, which is retryable, for a sandbox it could not reach, and `501 unsupported_backend` to a range for a machine whose size cannot change while it runs.

## Compatibility

The new error codes are additions, so the API minor becomes 1.17.
The three `403` gates and the autosize status change from `404` to `503` are narrowing under the compatibility rule in `docs/product/reference/api-surface.md`, which asks for a new major.
This decision makes a one-time exception and keeps major 1.
Serving the old behavior beside the new one would keep the hole open, and the listener is reached only through a trusted caller that chooses the tenant it states.

The same two codes became new answers on the size, automatic sizing and volume routes in that round.
They are sent there whatever version the request states, because they refuse for load a request that waited before.
The bounds on stops, suspensions and destroys were added after 1.17, in the round that made the minor 1.18.
`429 sandbox_busy` and `503 runtime_busy` already existed and are new answers on three existing routes.
`429 turn_busy` did not exist before 1.18: that round added it for the terminal routes (ADR 0095) and for these three.
On a stop, a suspension or a destroy it names a condition that was already answered, a turn that was not free in time or a record another request changed first, which was the retryable `500 state_store_failure`.
A changed status for an existing condition is not an addition, so `turn_busy` is sent on these routes only to a request that states 1.18 or later, through the mechanism ADR 0091 describes for `operation_in_progress`.
A request that states an earlier version, or none, is still answered `500 state_store_failure` with `retryable` true.
An earlier revision of this decision sent `429 turn_busy` to every caller and said the code already existed.

## Deployment order

This decision breaks every caller that does not send the platform tenant on `PUT /v1/prewarm`, `POST /v1/prepared/prune` or `GET /v1/capacity`: each receives `403 platform_only`.
The MIOSA control plane must send the platform identity, the tenant `soma-platform`, on all three before any host runs this build.

A control plane that calls any of the three routes must state the `soma-platform` tenant before a host runs 1.17.
A caller that sets the prewarm targets under a tenant name of its own is refused by 1.17, and the host then keeps whatever targets it already had.
Hosts at 1.16 and earlier accept `soma-platform` on all three routes, so the caller can change first with no loss.

1. Deploy the caller that states `soma-platform` for `PUT /v1/prewarm`, `POST /v1/prepared/prune` and `GET /v1/capacity`.
2. Confirm on a 1.16 host that its prewarm targets are still set.
3. Deploy 1.17 to the hosts.

Do not deploy 1.17 to a host whose control plane has not completed the first step.
Rolling a host back to 1.16 needs no change in the caller.

## Consequences

A tenant can no longer read the host's load, empty its warm pool, or release its prepared Generations.
A tenant can still read what the host keeps warm and which images are launched on it without a warm machine, through `GET /v1/prewarm`.
A client that sends more concurrent requests to one sandbox than its share must handle `429 sandbox_busy` by retrying; before, it waited for the turn or received `503` when the pool was full.
A two-worker service lets one sandbox have one such request in flight, so a service meant for concurrent use of one sandbox needs at least five workers to reach the floor of four.
A stop of a sandbox whose command runs longer than 30 seconds is answered `429 turn_busy`, or the retryable `500 state_store_failure` when its request does not state 1.18, and must be sent again, or replaced by a destroy; before, it waited for the command.
A stop that waits does not queue ahead of commands already waiting for the same sandbox, so a caller that keeps sending commands can keep a stop waiting, and a destroy is what ends such a sandbox.
A runner client must handle `429 TENANT_BUSY` on a destroy by waiting `retry_after_ms` and sending it again; before, a runner destroy was never refused for its tenant's share.
A runner client must handle `429 SANDBOX_BUSY` and `429 TENANT_BUSY` on its commands, file calls, read of one sandbox, pause, resume, checkpoint, egress and tunnel routes by waiting `retry_after_ms` and sending the call again; before, those calls waited on a worker, and one tenant could hold all of them.
One tenant can hold at most three quarters of the workers through the runner.
A runner destroy of a sandbox that something else holds for longer than 30 seconds, such as a long file transfer or another process on the same state root, is answered `409 SANDBOX_BUSY` and must be sent again; before, it waited.
Between that answer and the destroy that finishes it, the runner lists the sandbox as live while its commands are refused.
An expired sandbox whose reaper destroy gave up is tried again by each later sweep and writes no `expire` line until one succeeds.
[ADR 0105](0105-bounded-termination-waits-and-launch-settlement.md) records the engine and host interfaces these bounds are built on, and their limits.
In a pool of fewer than sixteen workers the shares of stops and destroys round up to one worker each, so one tenant can hold more than seven eighths of it.
The runner's egress window sweep holds facades outside these shares: a sixteenth of the pool, at least one and at most eight ([ADR 0096](0096-egress-windows-on-the-loopback-listener.md)).

## Evidence

The author of the first change reported that `crates/soma-api/tests/admission.rs` and the version tests of `soma-api` passed, and that its other integration tests passed when run one by one.

The authors of the later bounds reported these tests as passing, against a route double and an in-memory store.

- `a_sandbox_with_stops_waiting_refuses_the_next_stop_and_can_still_be_destroyed` and `a_sandbox_with_its_share_of_requests_waiting_refuses_the_next_but_can_still_be_ended` cover the bounds for one sandbox.
  The second also sends each size and automatic sizing route, and the attach, detach and destroy of a volume, to a sandbox with its share waiting.
  Its author reported that it fails when the size routes are not counted.
  It stops at the first route that is not refused, so that failure says nothing of the routes after it: the automatic sizing routes and the volume operations that name their sandbox in the body were not left uncounted on their own to see the test fail.
- `a_volume_with_its_share_of_reads_waiting_refuses_the_next_and_another_volume_is_read` covers the read of a volume, and its author reported that it fails when that read is not counted.
- `a_tenant_with_its_share_of_requests_waiting_is_refused_and_another_tenant_is_served` covers the bound for one tenant on commands, through the real accept loop with eight workers.
- `an_ending_the_facade_gave_up_waiting_for_is_answered_as_the_callers_version_names_it` covers the stop, suspension and destroy routes, for a request that states 1.18, one that states 1.17 and one that states no version.
- `a_bounded_stop_gives_up_while_a_command_runs_and_succeeds_once_it_has_ended` covers the engine's bounded wait.
- `a_destroy_that_gave_up_waiting_is_answered_busy_and_finished_by_its_repeat` and `an_expired_sandbox_whose_destroy_gave_up_is_ended_by_a_later_sweep` cover the runner.
- `a_tenants_slow_endings_hold_neither_another_tenants_nor_its_own_idle_sandboxes` in `crates/soma-api/src/runner/service/reap_tests.rs` covers the reaper's places against a fake host.
- `file_calls_at_one_sandbox_are_held_to_its_share_of_the_pool`, `a_caller_that_goes_away_keeps_its_place_until_its_call_ends`, `commands_and_forwarded_calls_are_held_to_the_tenants_share_of_the_pool` and `calls_that_wait_for_the_machines_host_are_held_to_the_sandboxes_share` in `crates/soma-api/src/runner/service/turn_tests.rs` cover the runner, on a real pool of facades wired through `Backend::sharing` and a fake host.

- `a_destroy_takes_one_of_its_tenants_places_in_the_admission_the_runner_was_given` in `crates/soma-api/tests/runner/admission.rs` starts a runner through `runner::spawn` with bounds for a pool of sixteen workers, which leave one place for a tenant's destroys, and checks that a second destroy of that tenant is refused; its author reported that it fails when `spawn` stops sharing the admission and when a destroy takes no place.

- `a_file_change_whose_caller_went_away_while_it_waited_is_never_sent` in `crates/soma`, `a_file_change_whose_caller_goes_away_before_its_turn_is_never_sent` in `crates/soma-local`, and `only_a_client_that_ended_its_connection_is_gone` and `a_write_whose_client_went_away_never_reaches_its_target` in `crates/soma-api` cover a filesystem call whose caller left, over a gated backend, a machine host that accepts nobody, a loopback socket and the runner's in-memory guest.
  `a_save_its_http3_client_gave_up_on_does_not_land_on_a_newer_one` covers it over HTTP/3, for a stopped answer and for a closed connection, on a real QUIC connection and a fake facade.

No test covers the bound for one tenant on stops, or on destroys on the loopback listener, and none shows a stop being starved by commands.
The author of this record did not rerun them.
The full suite was not run, no control plane was tested against this build, and nothing was run on KVM.
