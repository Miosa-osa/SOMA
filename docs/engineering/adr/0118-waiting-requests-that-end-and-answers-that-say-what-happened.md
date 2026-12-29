# 0118 - Waiting requests that end, and answers that say what happened

Status: Proposed

The project owner chose the direction of every decision in this record on 2026-12-29.

## Context

Commands, filesystem calls and terminal calls wait for one turn at their sandbox.
[ADR 0115](0115-platform-only-host-routes-and-admission-refusals.md) gave up a waiting filesystem call whose caller has gone away, and left commands out, because the client of a command may leave on purpose and the runner keeps the result of one for the journal.

A client with a time limit reported such a command as unanswered while it still waited behind a long one.
It ran all the same once the long one had ended, so a person or a program that sent it again had it run twice.

## A command nobody waits for is not started

This replaces the sentence of ADR 0115 that excepted commands.

A command that still waits for its sandbox when its caller has closed the connection is given up and never runs.
A command that was sent to the machine is not touched: it runs to its end, and the runner journals it with its exit code as before.

- The engine asks about ten times a second while the command waits for the Instance turn, and the client of the KVM machine host does while it waits for that host.
  Both use the `soma::FileCaller` that filesystem calls use, through `ExecuteMachineRequest::asked_by` and `ExecutionRequest::caller`.
  The type keeps its name, because it is public and says the same of both.
- The command ends as `MachineBusy`, which already means a command that did nothing.
  Nothing is recorded for its operation, so the same operation can be sent again and then runs once.
- The caller is also asked after the engine had to learn from the machine how an earlier command ended ([ADR 0117](0117-a-machine-outlives-the-process-that-ran-its-command.md)).
- On the loopback listener the caller is the connection.
  A client that ended only its sending side cannot be told from one that left, so it is taken for gone, but only while its command waits.
- On the runner the caller is the request, for `exec` and for the command of a create, and the reader of the events for `exec/stream`.
  A command given up there is journaled with status 429 and no exit code.
- A command that is served at once is never asked about, so a client that sends a command and leaves without waiting still has it run when the sandbox is free.
  One that wants a command to run whatever becomes of its connection keeps the connection until the command has started, which `exec/stream` shows with its first output.
- A caller that leaves in the moment its command is sent does not stop it.

Terminal calls are not given up this way.
A command through the command line ends with its process while it waits, and one through the MCP server is not given up when its client cancels it.

No API version is needed for this: the only caller whose answer changes is one that is not there to read it.

### Alternatives considered

- **Answer a command that has waited too long.**
  A command has no bound on its wait that suits every caller, and a caller that has one states it by leaving.
- **Stop a command that has started when its caller leaves.**
  Its effects may be half done, and callers leave long commands on purpose.

### Consequences

- A caller that timed out behind a busy sandbox may send its command again without having it run twice, unless the first one had started.
- A client that sent a command to a busy sandbox and left on purpose, counting on it to run later, must now wait for it to start.

### Evidence

- `crates/soma/tests/durable_lifecycle/left_command.rs` covers the engine: the waiting command never runs, the started one runs to its end, and the same operation then runs once.
- `a_command_whose_caller_goes_away_before_its_turn_is_never_sent` in `crates/soma-local` covers the machine host's client, buffered and streamed, against a socket that accepts nobody.
- `crates/soma-api/tests/caller_left.rs` covers the loopback listener on a real socket, and `crates/soma-api/tests/runner/command_left.rs` covers `exec` and `exec/stream` over HTTP/2, both with a facade in place of KVM.

Each fails when the caller is not handed on; the one for the machine host then waits longer than its test may take.
Nothing was run on KVM, and no test covers the command of a create, or HTTP/3.
