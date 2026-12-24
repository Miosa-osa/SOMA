# 0095 - Terminal calls that do not wait for a command, and the output of a stopped command

Status: Proposed

## Context

A sandbox's machine serves one operation at a time.
The engine holds one exclusive turn for a whole command, filesystem call or terminal call, and the guest agent answers nothing else while a command runs.
A terminal call made while a command runs therefore waits for the command to end, which can be minutes.
A caller with a shorter timeout reads that wait as a dead terminal and closes it, and each of its timed-out calls keeps a pooled facade waiting for the turn after the caller has gone.

A terminal read that waits for output holds a pooled facade for the whole wait.
A client relaying a terminal reads again as soon as it is answered, so each open terminal holds one facade nearly all of the time, whether or not anyone is typing.
The bounds of [ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md) are per sandbox and per tenant, and do not see one read at each of many sandboxes.
With as many idle terminals as workers, every other request on the host is refused `503 runtime_busy`.

A command that ran past its output allowance is answered `413 output_limit`, and one past its deadline `504 guest_timeout`.
Both ran, with their side effects, until the guest stopped them, and the engine keeps the output they wrote until then.
The answer dropped that output, and a caller that maps `413` to a request that was too large told its user the command was never run.

A client has no way to learn that a sandbox has one terminal session, or how many bytes one write may carry.
The MIOSA control plane sent a session identity the routes refuse as an unknown field, and typed a session's working directory and environment in one write that can exceed the limit.

## Decision

### A terminal call may bound its wait for the sandbox

`StateStore` gains `turn_within(instance_id, wait)`, which answers `None` when another caller still holds the turn once `wait` has passed.
Its default waits as `turn` does and never answers `None`.
The file store and the in-memory store override it; the file store asks for the advisory lock every 5 milliseconds, because the kernel offers no timed one.
A bounded waiter does not queue behind the lock, so a caller waiting without a bound may be served before it.

`PtyMachineRequest::within(wait)` makes a terminal operation use it.
An operation that gives up fails with the durable store's `Conflict`, having addressed nothing.

The terminal routes accept an optional `turn_wait_ms`, from 0 to 60000.
A call that could not start within it is answered `429 turn_busy`, which is retryable, and nothing was typed, read, resized, opened or closed.
A call sent while the sandbox is being launched is not answered `turn_busy`: a launch holds the turn, and the engine answers a terminal call behind one as an unfinished operation, with or without a bound, which the route reports as ADR 0091 describes.
A call without the field waits as before.

### Waiting terminal reads may hold half of the pool

At most half of the service's workers, and one in a pool of one, may be held by terminal reads waiting inside a guest.
A read with a `wait_ms` beyond that bound is still served.
The service makes reads that do not wait, each on a facade of its own, and sleeps up to 100 milliseconds between them while holding none, until one returns output, the session ends, a call fails or the wait has passed.
Its answer is the one a waiting read gives, at most 100 milliseconds later than the output arrived.

The bound is on the pool, so it is one count for every surface that leases from it.
The public runner forwards `POST /api/v1/sandboxes/{id}/terminal/read` to the loopback handler on a facade from the same pool.
A forwarded read that waits takes a place in the same count, and holds it until its facade call ends, which can be after a caller that went away.
A forwarded read beyond the bound is served by the runner the way the loopback listener serves one, with its task sleeping between reads that do not wait.
`Server-Timing` on such an answer sums the `pool` and `exec` of its reads, and leaves the sleeps between them out of both.

The service gives its runner the loopback listener's count through `runner::spawn`, which takes the listener's `CreateAdmission` and shares it with `Backend::sharing`.
As first built, the library offered `runner::spawn` without an admission and `runner::spawn_on` with a backend the caller had built; both are gone, so a runner cannot be started with a count of its own (ADR 0115).
`Backend::sharing` hands over the listener's bounds on turn-taking calls with the count of waiting reads (ADR 0115); it replaces `Backend::with_terminal_waits`, which this decision first added and no release carried.
`runner::spawn` and `Backend::new` are unchanged, and a runner started with them counts its reads against a bound of its own, sized for the default pool of 512 workers.
`admission::PolledRead` is the part both surfaces share: which request is a waiting read, the read each poll sends, and whether an answer ends the wait.

### A stopped command's refusal carries its output

`413 output_limit` and `504 guest_timeout` on `POST /v1/sandboxes/{instance}/commands` keep their status, code and `retryable`.
Their envelope's `result` is now the command report a completed command returns: `instance_id`, `execution` (`output_limit_exceeded` or `timed_out`), `stdout` and `stderr`.
The output is what the guest had captured when it stopped the command, which after `output_limit` is never more than the allowance.
Every other failure of the route keeps a null `result`.

### The version route states the terminal's limits

`GET /v1/version` reports `terminal`, with `sessions_per_sandbox` (1), `max_input_bytes` (4096), `max_wait_ms` (60000), `max_columns` and `max_rows` (1024 each).

## Not decided here

A terminal call still cannot be served while a command runs: the guest agent serves one operation at a time, and `turn_busy` only tells the caller so promptly.
Serving both at once needs a guest agent that answers a terminal while it runs a command, which changes the guest protocol and must be proven on KVM.

A sandbox still has one terminal session.
Several sessions, and an open that takes a program, a working directory and an environment instead of having them typed, are features of the guest protocol that no one has decided to build.

## Compatibility

Every change is an addition under the rule in `docs/product/reference/api-surface.md`: one optional request field, one error code, and response fields.
A caller that does not send `turn_wait_ms` never receives `turn_busy`.
A caller that ignores `result` on a refusal reads `output_limit` and `guest_timeout` as before.
`turn_wait_ms` is refused as an unknown field by a service older than the minor that adds it, so a caller that sends it names that minor in `soma-api-version`.

`StateStore::turn_within` has a default, so a store outside this repository still compiles, and waits without a bound.

A program that embeds the runner with `runner::spawn` must now pass the `CreateAdmission` its loopback listener counts against, and no longer compiles until it does; one that passes a second admission of its own keeps two separate counts, so its waiting reads can together hold more than half of that pool.
The `soma-api` binary shares the count.

## Consequences

- A relay can keep a terminal open across a long command by retrying `turn_busy`, instead of timing out.
- A terminal that stays over the bound on waiting reads addresses its guest up to ten times a second instead of once per wait.
- Idle terminals can no longer hold more than half of the pool, so a host with more open terminals than half its workers serves the excess with up to 100 milliseconds of added latency.
- A refusal of a stopped command can be as large as a success: up to the output allowance, base64 encoded.

## Evidence

Tests pin the bounded turn in the file store and the engine, the `turn_busy` refusal, the output carried by both stopped-command refusals, and other requests being served while one waiting read per worker is in flight.
The last is pinned twice, once through the loopback accept loop and once through the runner's request handling over a pool of four facades.
They run against the engine's test backend, the route tests' facade and the runner's flow double.
No test starts both listeners on one pool, so the shared count across them is shown by construction in the binary's startup and not by a test.
Nothing was run on KVM, and no control plane was run against this build.
