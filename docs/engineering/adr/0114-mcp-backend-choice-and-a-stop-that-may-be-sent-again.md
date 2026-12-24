# 0114 - What an open backend choice means to the MCP server, and a stop that may be sent again

Status: Proposed

## Context

`soma` and `soma-mcp` share a state root on a developer's machine, and a sandbox is served only by the backend that launched it.

Since commit `6d4c045` the MCP server no longer hands an open backend choice to the local runtime's automatic selection.
Before it, a tool call that left the backend as `auto` or `local` got that selection, which on Apple Silicon macOS picks Docker when its daemon answers, and a call could also name Docker.
The change alters a trust assumption, what kernel isolation a tool call may accept, and no decision recorded it.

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

## Consequences

Over the shared state root, while Docker's daemon answers, neither surface reaches the other's sandbox by default.

- A sandbox `soma` launched on Docker through `--backend auto` is refused by an open call to `soma-mcp`, and is reached by starting `soma-mcp --backend docker`.
- A sandbox an open call to `soma-mcp` launched is an Apple virtual machine, which `soma` with `--backend auto` refuses, and is reached with `soma --backend macos`.
- That refusal comes from the engine's check of the record's backend and surfaces as a state-store failure of kind `Corrupt`, which reads as a permanent fault of the store and not as a backend mismatch.
  Naming it for what it is needs a change in the engine and is not decided here.
- The help text of both `--backend` options, the description of the `backend` input of the MCP tools, `docs/product/integrations/agents.md` and `docs/engineering/architecture/how-it-works.md` state the difference.

## Upgrade and rollback

- A sandbox that a `soma-mcp` from before commit `6d4c045` launched on Docker through an open call is, after the upgrade, refused by an open call and needs `soma-mcp --backend docker`.
- After a rollback to such a build, an Apple virtual machine launched by an open call of this build is refused by an open call while Docker's daemon answers, by the same check.
- No record changes format, so nothing is migrated; a sandbox is reached again by naming its backend.

## Evidence

The authors of the changes reported these tests as passing.

- `an_open_call_on_macos_is_an_apple_machine_unless_the_operator_chose_docker` covers the rule as a pure function, on Linux.
- `a_stop_that_found_an_interrupted_command_may_be_sent_again` and `only_a_stop_may_resend_after_an_interrupted_command` cover the two mappings.
- `a_stop_that_finds_an_interrupted_command_succeeds_when_sent_again` covers the engine behavior the mappings rest on, with a test backend.

No test would fail if the mapping were no longer wired into the stop of either surface.
Nothing was run on macOS, and nothing was run on KVM.
The author of this record did not rerun the tests.
