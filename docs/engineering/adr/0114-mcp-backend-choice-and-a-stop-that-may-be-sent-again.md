# 0114 - What an open backend choice means to the MCP server, and a stop that may be sent again

Status: Proposed

## Context

`soma` and `soma-mcp` share a state root on a developer's machine, and a sandbox is served only by the backend that launched it.

The MCP server no longer hands an open backend choice to the local runtime's automatic selection.
The change is part of the same branch as this record, so this record names it by its rule and not by a commit.
Before it, a tool call that left the backend as `auto` or `local` got that selection, which on Apple Silicon macOS picks Docker when its daemon answers, and a call could also name Docker.
The change alters a trust assumption, what kernel isolation a tool call may accept, and no decision recorded it.
The subject line of the commit that made it says the two surfaces agree on the automatic backend.
They do not, on purpose, as the decision below states, and a pushed subject line is not reworded, so this record is what holds.

Separately, a stop that finds a command whose host process died reports the interruption and ends the record, and the same stop sent again then succeeds.
Both surfaces reported that failure as final.

## Decision

### The backend of a tool call

`crates/soma-mcp/src/local/backend.rs` holds the rule.

- A tool call that leaves the backend as `auto` or `local` on macOS, on a server whose operator fixed no backend, runs on the Apple virtual machine.
- A tool call can never choose Docker.
- Docker is used only when the operator starts the server with `--backend docker`.
  That fixes one backend for every call, and a call that names another backend is refused as unsupported.
- This is deliberately not what `soma --backend auto` does on the same host, where the open choice goes to the local runtime and Docker is picked whenever its daemon answers.
  A person at a command line can see and accept a shared kernel, and an agent's tool call cannot accept it for them.

### A stop that found an interrupted command

- `soma machine stop` reports that failure as `guest_interrupted` with `retryable` true and the message "a command was interrupted and its sandbox released before this stop was recorded; send the stop again to record it".
  The code and the exit status are unchanged.
- The MCP tool `soma_stop` no longer marks the same failure, of kind `internal`, as permanent.
- Every other command and tool reports an interrupted command as not retryable, as before.
- `soma-api` answers the same way: `502 guest_interrupted` has `retryable` true and the message above from `POST /v1/sandboxes/{instance}/stop`, and `retryable` false from every other route.
  Before, it answered `retryable` true everywhere, which told the caller of a command to send again what can only find no sandbox.

### A launch that is cancelled

- A `soma_launch` whose caller cancels it while it runs still ends its launch, and then destroys the sandbox, because no answer tells the caller the ID the server made for it.
- A sandbox whose `instance_id` the call named is left alone: the caller can find it, and the call may have been the repeat of a launch whose sandbox is in use.
- A destroy that fails is written to standard error, and the sandbox is still listed by `soma_list`.
- A client that only closes its connection cancels nothing.

## Consequences

Over the shared state root, while Docker's daemon answers, neither surface reaches the other's sandbox by default.

- A sandbox `soma` launched on Docker through `--backend auto` is refused by an open call to `soma-mcp`, and is reached by starting `soma-mcp --backend docker`.
- A sandbox an open call to `soma-mcp` launched is an Apple virtual machine, which `soma` with `--backend auto` refuses, and is reached with `soma --backend macos`.
- That refusal comes from the engine's check of the record's backend and surfaces as a state-store failure of kind `Corrupt`, which reads as a permanent fault of the store and not as a backend mismatch.
  The check covers a command, a stop and a destroy of a machine that ran, and since the round that followed a review also a destroy of a record whose launch was left unfinished or failed, and a termination sent again against a record left `Terminating` (ADR 0105).
  As first written, this record said the check refused every such request, while a destroy of a record left launching went ahead through the other backend and recorded as destroyed a machine that still ran.
  Naming it for what it is needs a change in the engine and is not decided here.
- The help text of both `--backend` options, the description of the `backend` input of the MCP tools, `docs/product/integrations/agents.md` and `docs/engineering/architecture/how-it-works.md` state the difference.

## Upgrade and rollback

- A sandbox that a `soma-mcp` built before the rule in `crates/soma-mcp/src/local/backend.rs` launched on Docker through an open call is, after the upgrade, refused by an open call and needs `soma-mcp --backend docker`.
- After a rollback to such a build, an Apple virtual machine launched by an open call of this build is refused by an open call while Docker's daemon answers, by the same check.
- No record changes format, so nothing is migrated; a sandbox is reached again by naming its backend.

## Evidence

The authors of the changes reported these tests as passing.

- `an_open_call_on_macos_is_an_apple_machine_unless_the_operator_chose_docker` covers the rule as a pure function, on Linux.
- `a_stop_told_to_send_again_is_recorded_when_it_is_sent_again` in `crates/soma-cli/src/app/failure_tests.rs` and `a_stop_told_it_may_be_sent_again_is_recorded_when_it_is` in `crates/soma-mcp/src/local/failure_tests.rs` take the failure from a real engine over a test backend: a first engine dies inside a command, a second engine over the same store sends the stop, and the engine's answer goes through `stopped`, the function in `crates/soma-cli/src/app/operation.rs` and in `crates/soma-mcp/src/local.rs` that each surface answers every stop with.
  Each asserts that the first answer is retryable and carries the receipt, and that the identical stop is then answered as stopped.
- `a_command_that_finds_itself_abandoned_is_not_told_to_ask_again` in both files shows the same condition reported by the command itself is not retryable.
- `a_stop_that_finds_an_interrupted_command_succeeds_when_sent_again` covers the engine behavior the mappings rest on, with a test backend.

`only_a_stop_that_finds_an_abandoned_command_is_worth_sending_again` in `crates/soma-api/tests/command_stopped.rs` sends the engine's two failures through the HTTP routes.

These replace two tests that read the mapping tables back and could not fail for what they named.
A first version of them called `stop_failure` and `map_stop_failure` directly, so pointing either surface's stop at the general mapping again left them green.
`stopped` is now the one place on each surface that chooses the stop's mapping, and the tests fail when it chooses another.
The dispatch arm that calls `stopped` takes the local runtime, which no test can build without a backend, so a stop routed around `stopped` altogether would still not be caught.
Nothing was run on macOS, and nothing was run on KVM.
The author of this record did not rerun the tests.
