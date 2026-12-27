# 0117 - A machine outlives the process that ran its command

Status: Proposed

## Context

[ADR 0010](0010-durable-managed-lifecycle-state.md) says that an interrupted execute leaves command completion uncertain, so the Machine is unavailable "until owned cleanup or an explicit recovery contract proves safety".
Only the cleanup was built.
When `soma-api` was restarted or crashed while a command ran, the next request to that sandbox released its machine and its private disk and answered `guest_interrupted`.

A hosted machine is held by a process of its own, which does not end with `soma-api`.
Its command therefore runs to its end and the machine is healthy, so a routine restart of the API cost every sandbox that was busy at that moment.

## Decision

This record is the recovery contract ADR 0010 left open.

The engine asks its backend what became of the command, with `Backend::command_end`, before it decides anything about an Instance whose record says `executing` while the caller holds its turn.

- `Ended` keeps the machine.
  The record goes back to active, with a tombstone for the interrupted operation, and the request that found it goes on as usual.
- `StillRunning` changes nothing, and the request is refused as `MachineBusy`, which a caller may send again.
- `Unknown` is every other case, and the machine is released as before.
  It is the default of the trait, so a backend with no proof keeps the old rule.

The hosted KVM backend is the only one that answers anything but `Unknown`.
Its proof is an answered inspection.
A machine host serves one caller at a time, in the order they connected, and it finishes a command before it hears the next caller, also when the command's caller is gone.
An inspection it answers therefore follows the end of every command sent before it, and it is answered only for a machine whose worker runs and whose session is usable.
A session that a failed command left unusable is refused, which is `Unknown`.

Commands, filesystem and terminal operations, stops and suspensions ask first.
A destroy does not: it ends the machine either way and must not wait for a command.

The tombstone keeps the rule that an uncertain command is never run twice.
Sending the same operation again answers that its replay is unavailable.
Its status is a signal nobody could name, which every build of the store reads, so an older build can still open the record.

## Alternatives considered

- **Report the interruption once and keep the machine.**
  The request that finds the record is seldom the one whose command was lost, so it would fail for something its caller did not do.
- **Read the command's result back from the host.**
  The host drops an answer nobody takes.
  Keeping it needs a bounded store of results in every host and a new call, and it can be added later without changing this contract.
- **Ask the guest.**
  The host's order already proves the end, and a question to the guest would need a new guest API level.

## Consequences

- A restart or a crash of `soma-api` no longer costs a sandbox that was running a command.
  The caller whose connection was cut still does not learn how its command ended.
- The first request after a restart waits up to two minutes for a command that still runs, and is then refused as busy.
  Before this, that request ended the sandbox.
- A stop that finds such a command waits for it like for any other command, and no longer has to be sent twice ([ADR 0114](0114-mcp-backend-choice-and-a-stop-that-may-be-sent-again.md)) when the command is over.
- A machine host that dies still costs its machine, because the host is what holds it.

## Evidence

`crates/soma/tests/durable_lifecycle/abandoned_command.rs` covers the engine, and `crates/soma-local/src/backend/kvm/host/tests/command_end.rs` covers the order in which a host answers.
