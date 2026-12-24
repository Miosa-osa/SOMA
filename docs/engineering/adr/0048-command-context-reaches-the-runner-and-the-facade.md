# ADR 0048: Carry a command's environment, working directory and user from the runner to the guest

## Status

Proposed.

## Context

The guest protocol has carried a command context since the application frame gained it: up to 64 environment pairs, an absolute working directory, a user, and up to 32 KiB of standard input (`soma_guest::CommandContext`).
The guest agent applies all four.
Nothing above the guest sent them.
`DirectCommand` had no context, the KVM backend built every guest command with `GuestCommand::new`, and the runner refused a `cwd` outright with `RUNNER_UNSUPPORTED_REQUEST`.
A caller that needed a working directory or a variable had to embed it in a shell string.
That is the only reason the control plane could not give a SOMA sandbox the same exec contract it gives a Firecracker sandbox.

## Decision

1. `soma::CommandContext` is a bounded portable value with the guest's own bounds.
   `DirectCommand::with_context` attaches it and refuses a command whose whole encoded size no longer fits one guest record.
   An empty context is the default and changes nothing.
2. The request fingerprint covers the context only when it is not empty.
   Every fingerprint taken before this change, and every command without a context, is byte for byte unchanged.
   A frozen vector pins that.
3. The runner's exec body accepts `cwd`, `env` (an object of string values) and `user`.
   The verdict on a context is the guest constructor's: `GuestCommand::with_context` runs in the runner's admission step, before a machine is asked, so a context the guest would refuse is a 400 or 413 and never costs the sandbox.
   `env` decodes in sorted key order, so one body is always one environment.
   `stdin` (UTF-8 text) or `stdin_base64` carries up to 32 KiB of standard input; sending both is refused.
   A jailed worker's control packet holds 144 KiB (`MAX_REQUEST_BYTES`), so all 32 KiB fit on that road too, in hexadecimal.
   As first built the packet held 16 KiB, and standard input past about 7 KiB was refused there.
4. The KVM backend lowers the context into the guest command on every road a command takes:
   - A machine held in the calling process builds the guest command with the context.
   - A resident machine host receives a command without a context as the existing `Execute` call and a command with one as a new `ExecuteInContext` call.
   - A jailed worker receives a command without a context as the existing `execute` control word and a command with one as a new `execute_in` word, whose fields are `x`-prefixed hexadecimal so an empty value is still a token.
     The worker decodes it through the guest constructor, so a packet that decodes is one the guest carries.
   A host or worker built before this change does not name the new variant or word and refuses it, where an optional field on the old form would have been ignored and the command run without its environment.
   The jailed control packet is one datagram of at most 144 KiB, which is sized to hold the hexadecimal of any command the guest protocol carries (just under 64 KiB); a request that does not fit it is refused as a rejected workload before any worker is addressed.
   Amended on 2026-12-24: the runner's own command line, which contract C2 carries as one string in `exec`, `exec/stream` and the `run` block of a create, is always run by the guest's `/bin/sh -c --`, or by `/bin/sh -lc --` on a host that sets `shell_free_exec` to `false`.
   Until then a line that looked like plain words ran as its own argument vector, and the runner took a newline for a space, so `cp a b` followed by `rm a` on the next line ran as one `cp` with four operands, and `rm -f a` followed by `touch b` deleted `b`.
   The runner no longer reads the line, because no line is provably the same without a shell: a shell exports `PWD`, runs a script that has no `#!` line, and reports a missing program in its own words.
   The `--` keeps the shell from reading a line that begins with `-` or `+` as options of its own.
   A line of 4097 to 32768 bytes sent without standard input is the one exception to that form, because a guest agent below API level 3 takes no argument over 4096 bytes ([ADR 0051](0051-guest-api-level-and-ranged-files.md)).
   It travels on standard input, and the same shell reads it with `cat` and evaluates it, with the profile the shell read, the same `$0`, and the null device for standard input.
   It used to be written to a file in `/tmp` and run by a second shell found through the caller's `PATH`, so it failed with an unwritable `/tmp` or a `PATH` without `sh`, and lost what the profile had not exported.
   Two differences from a short line are left: the shell names `eval` in some of its own messages, and an image without `cat` answers exit code 126.
   The setting keeps its name because hosts are configured with it, and it now chooses only whether the shell is a login shell.
   Callers see these changes for a line of plain words:
   - A program that is missing is a completed command with exit code 127, and one that cannot be executed is one with exit code 126.
     Where the line began with an absolute program, the same request was answered `400 EXEC_SPAWN_FAILED` with an `errno`.
     That code now means that `/bin/sh` itself could not be started, or that the guest could not enter the `cwd` the request names, and its message says so.
   - An `env` name that is not a shell identifier, which is letters, digits and underscores without a digit first, may be dropped by the guest's shell before the program starts, and no error says so.
     On a development host `dash` drops `npm.x` and `my-var`, and `bash` keeps them.
     The runner still accepts such a name, because the shell that decides is the image's own.
   - A line over 4096 bytes sent with standard input is one argument, so a guest below API level 3 refuses it with `422 GUEST_AGENT_OUTDATED`, where words of at most 4096 bytes each did run there.
   - A line over 32768 bytes is refused as too large on every guest, where words that each fitted the argument bound were sent.
   An image without `/bin/sh` runs no runner command, where a line of plain words that began with an absolute program did run there; the platform's file calls and the loopback `commands` route, which takes an argument vector, need no shell.
   On a development host with `dash`, and not in a guest, the median of 1,500 runs of `uname -s` was about 1.8 ms through `/bin/sh -c`, 1.6 ms through `/usr/bin/env`, 0.85 ms directly and 6.2 ms through a login shell.
   Nothing was run on KVM.
5. The Docker and macOS backends refuse a command that carries a context with `Unsupported`.
   Running it without the context would be a different command.

## Consequences

- The wire contract between the guest and the host does not change, so no Generation is recertified.
- A new parent talking to a host process started by an older build gets a refusal for a context command and keeps working for every other command.
- A context travels through the idempotency fingerprint, so replaying an operation with a different environment is a conflict rather than a replay.
- The bounds exist twice, in the facade and in the guest crate, as they already do for the command itself.
  A test in `soma-api`, which depends on both, pins them to each other, including a slide across the record boundary.

## Not decided here

Persisted sandbox environment, streaming file transfer, a guest `Stat` and `Rename` request, and incremental exec output are separate decisions, planned outside this repository.
