# ADR 0051: Guest API level, stat, rename, and ranged files

## Status

Proposed.

## Context

The guest file protocol moved whole files only, could not say how big a file is, and could not replace a file atomically.
A caller that edits a large file, or publishes a configuration file safely, needs a byte range, a size, and a rename.
Adding a request tag is not safe by itself: a guest that does not know a tag treats it as a protocol fault and ends the session.
So a host must know what the guest can do before it sends a new tag, and no rollout order may make a mixed pair fail.

## Decision

1. The file protocol gains `Stat` and `Rename` requests and a `Stat` outcome (kind, size, permission bits, modification time in seconds).
   `SetMode` already exists on the wire and is now reachable.
   Ranged reads and writes need no new tag: they are the existing offset reads and writes with a caller-chosen length.
2. The facade gains `Stat`, `Rename`, `ReadRange`, `WriteRange`, and `SetMode` operations, `Range` and `Stat` answers, and a `FileRefusal::Unsupported` cause.
   A ranged operation is bounded by the same 4 MiB as a whole-file transfer.
3. The host learns the guest's level with a probe that an older guest cannot mistake.
   It reads `/.soma/guest-api/<nonce>`, where the nonce is fresh random alphanumeric text chosen per session.
   A level 2 agent answers from memory, never from disk, with `"<level> <nonce>\n"`.
   The host accepts only that exact echo.
   Any other answer is level 1: a failure, a plain file, or file content planted at the path by a tenant.
4. The probe is lazy and cached for the session.
   It runs on the first level 2 operation, so a session that never uses one sends nothing new.
5. Against a level 1 guest a level 2 operation is answered `Unsupported` before anything is sent.
   The session is untouched and an upgraded guest answers the same request.
6. Paths (including the rename destination), modes, and range lengths are checked on the host before the wire, so a bad request is a refusal and never a protocol fault.
7. A level 2 guest also answers `ReadDirectoryDetailed`, a listing with each entry's size, permission bits, and modification time.
   The worker asks for it whenever the cached level allows and takes the plain listing otherwise.
   Entries from a level 1 guest carry no metadata, and the API says so (`metadata: "unavailable"`), so a client never reads unknown as zero.
   The listing stops early, and says more remain, when the next entry would not fit one record.
8. The new tag numbers are final and never reused: request `Stat` is 9, `Rename` is 10, `ReadDirectoryDetailed` is 11, and outcome `Stat` is 7 and `ListedDetailed` is 8.

## Consequences

- Any mix of host and guest works.
  Old host with new guest never sends a level 2 word.
  New host with old guest refuses cleanly.
  New with new works.
- The write path for the persisted environment can now be atomic: write a temporary file, then rename it over the target.
- A hostile workload cannot forge level 2 on an old guest, because it cannot know the nonce before the host sends it.
- A host that talks to a guest must keep one probe's worth of state per session.
- An older worker or host that receives a new facade operation fails to decode it and refuses it, rather than ignoring fields.

## Command size limits

These are deliberate, and a caller that exceeds one gets a named refusal, never an outage.

- The executable may be at most 4096 bytes (`MAX_FIELD_BYTES` in the guest protocol), each argument at most 32768 bytes (`MAX_ARGUMENT_BYTES`), and the whole command at most 65459 bytes counted the way the guest codec counts it (one record less its fixed part).
  A shell command run as `sh -lc <command>` is one argument, so a shell script longer than 32768 bytes is refused.
- Amended on 2026-11-20 ([SOMA#138](https://github.com/Miosa-osa/SOMA/issues/138)): the argument bound was 4096 bytes, and a real client sends a 12 KB script as one argument (ComputeSDK's `cpu-burst` bench sends its workload as one heredoc in one `command` string), so that client could not run at all.
  The command still travels as one `Execute` record, and the argument count (64) and the whole-command bound are unchanged.
  32768 is what one record carries beside the rest of a command: the body is 65481 bytes, and a 32768-byte argument with its two length bytes leaves 32711 for the fixed part, the program, the other arguments and the context.
  It is also the standard-input bound, so a script fits inline exactly when it fits on standard input.
  An agent built before this amendment still decodes at most 4096 bytes per argument (`LEVEL_TWO_ARGUMENT_BYTES`), and it stops serving on a record that carries more, which would lose the sandbox.
  So the new bound is guest API level 3, gated like the level 2 file operations: a command with an argument over 4096 bytes first learns the guest's level, once per session and only for such commands.
  A guest below level 3 is refused with nothing sent and the sandbox kept: the runner answers `422 GUEST_AGENT_OUTDATED`, not retryable, with `sandbox_alive`, the field and the 4096-byte limit, and says the Generation must be captured again with a newer agent.
  A larger argument therefore works only on a Generation captured with a level 3 agent.
  Until a review found it by reading, that answer was given only for a machine the host process holds itself.
  In a jail the worker took the refusal for a failed exchange and ended the machine, so the caller read a retryable outage and lost the sandbox.
  The worker now names the refusal to its supervisor (`GuestAgentOutdated` in `soma_vmm::FailureKind`), keeps the machine, and both roads give the same answer.
  The loopback listener answers `422 guest_agent_outdated`, a code it already had.
- The loopback `commands` route answers `413 command_too_large`, not retryable, and the message states both limits.
  The public runner already answered `413 RUNNER_COMMAND_TOO_LARGE` with the field and the limit.
  Before this change the loopback route answered a generic 400, and the control plane turned that into a retryable agent outage.
- The command is not carried past one record: a larger command buys nothing a file or standard input does not, and the jailed road's control packet (16 KiB, hex encoded, so about 8 KiB of command and standard input together) refuses a large command before its worker is addressed either way.
  Large payloads go on standard input (32 KiB on the resident road, bounded by the packet on the jailed road) or into a file through the file API.

## Long scripts

A shell command longer than one argument is not a dead end for the control plane.
The loopback `commands` route accepts `stdin` (base64, at most 32768 bytes decoded, `413 stdin_too_large` past it), and the control plane sends a command of 4097 to 32768 bytes as a short wrapper in `sh -lc` with the script on standard input.
Since the amendment above, a script of up to 32768 bytes also runs inline on a Generation whose agent has the new bound; the wrapper keeps working on every Generation.
The wrapper reads all of standard input into a private (mode 0600) file, runs it with `sh`, removes the file, and exits with the script's status.
Reading it all first means the script's own standard input is at end of file, never its remaining lines, which is what a command run directly sees.
Past 32768 bytes the control plane answers `422 COMMAND_TOO_LARGE`, not retryable, with that limit.
The limit on standard input is the guest protocol's (`MAX_STDIN_BYTES`); the jailed road's 16 KiB control packet bounds it lower there, and a request the packet cannot carry is refused by name.
