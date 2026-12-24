# 0081 - A bounded console for a serving machine

Status: Proposed

## Context

The 16550 model retained at most 256 KiB of guest console output and failed the run on the next byte.
That is right for a diagnostic boot, which runs under a deadline and proves something about its console.
It is wrong for a sandbox, whose kernel log and any tenant write to `/dev/console` accumulate for as long as it lives.
A guest could end its own machine by printing, and a long-lived one would do so in ordinary use.

## Decision

`crates/soma-kvm/src/x86_64/serial/capture.rs` gives the capture two overflow rules under the same 256 KiB bound.

- `Serial::new` refuses the byte that does not fit, and the run fails closed.
  The diagnostic kernel and halt boots use it.
- `Serial::serving` never fails a write.
  It keeps the first 128 KiB, which holds the boot log, and the most recent output.
  When it is full it releases the oldest output after the first 128 KiB, 32 KiB at a time, and leaves the line `[soma: console output dropped here]` where the first bytes were dropped.
  Every sandbox uses it, through `crates/soma-kvm/src/x86_64/sandbox/start.rs`.

`SandboxEvidence::serial` therefore no longer means every byte the guest wrote.
It means the retained bytes of a bounded console that may be incomplete.

The marker is in-band, and a guest can print the same bytes, so it is a hint for a reader and never proof that output was or was not dropped.
A live console tap is still offered every byte.

### The transmitter after a restore

A snapshot carries no register of the 16550 model, and adding one would make older builds refuse new snapshots.
A restored model therefore started with every interrupt disabled.
Linux caches the interrupt-enable register and writes it only on a change, so a guest captured while it transmitted never asked for the transmit interrupt again and its console stopped for good.
Kernel messages, which do not wait for the interrupt, still came out.

- Every machine built from a snapshot starts with the transmit interrupt enabled and raises it once, after the line is routed and the captured interrupt controller is installed.
  `Serial::rearm_transmitter` does it, called from `crates/soma-kvm/src/x86_64/sandbox/start.rs` for a cold restore, a resident restore, a fork and a resumed Suspension alike.
  A guest that was not transmitting answers the one interrupt with nothing to send.
- A capture is not refused while the guest transmits, because a guest could then block its own checkpoints.
- The guest agent opens the console with `O_NONBLOCK` for every line and gives a line up when the console takes no more for 100 ms.
  Before, a tenant that flooded `/dev/console` held the terminal.
  The agent answered a reconnect, and then waited behind that tenant in the console write that follows, before it served the next request.
  The symptom was a session that reported ready and then served nothing.
- A line the host acts on gets 5 seconds: the capture point, the power-off line, and the restart line that follows the end of every process.
  They are written when no tenant process runs, so only the terminal's own backlog is ahead of them.
- The power-off line and that restart line are drained, not only accepted.
  The host classes the reset by the bytes that reached the port, and the terminal accepts a line behind up to 4 KiB of backlog.
  The agent therefore asks the terminal with `TIOCOUTQ` until nothing is unsent, within the same 5 seconds, and only then resets the machine.
  A transmitter that has stopped, as in a guest an earlier build restored while it transmitted, delays the reset until those 5 seconds end.
  The capture point is not drained, because the host waits for that line itself.

Snapshot compatibility holds both ways.
The snapshot format and what is written to it are unchanged, so an earlier build restores a snapshot of this build and shows the old behavior.
This build restores a snapshot of an earlier build, and repairs one that was captured while the guest transmitted.
The agent's half is in the Generation, so it holds for Generations compiled with this agent and needs no matching host.

## Consequences

- A diagnostic line of the guest agent may be missing or cut short while something floods the console.
  The host decides nothing by such a line; the `AgentReadyLine` milestone is read from one and is then absent.
- A guest can no longer end its machine by filling its console.
- The absence of some bytes from `SandboxEvidence::serial` no longer shows that the guest never wrote them.
  Any check of the form "this value never reached the console" covers only the retained bytes.
  The secret delivery test in `crates/soma-kvm/tests/x86_64_snapshot_restore/capability/secret.rs` makes such a check, and it is complete only while that run prints less than the bound.
- The type and field of the public interface are unchanged, so no caller fails to compile; the meaning changed and callers must be read for it.
- After the first drop, lines are no longer timestamped.
  Lines completed within the first 128 KiB keep the time they had.

An out-of-band count of dropped bytes in the public `SerialCounters` would let a consumer detect a drop without trusting the marker.
It is not implemented, and it is listed in [decisions waiting for an owner](README-pending-decisions.md).

## Evidence

The author of the change reported that `a_serving_console_drops_its_oldest_output_instead_of_failing_the_guest` and the other touched serial tests passed.
They drive the port model directly.
Nothing was run on KVM, and no guest has overflowed a console under this rule.

For the transmitter after a restore, `a_restored_guest_that_was_transmitting_drains_without_writing_ier` drives the port model the way Linux's cached register does.
`a_flooded_console_holds_the_agent_up_for_a_bounded_time_only` and `a_line_the_host_reads_waits_for_room_and_arrives_whole` run the agent's console writes against a pseudo-terminal.
`a_line_before_a_reset_has_left_the_terminal_when_the_agent_goes_on` and `a_transmitter_that_has_stopped_delays_a_reset_until_the_deadline_only` run the wait before a reset against a model of a buffered terminal.
A pseudo-terminal always answers `TIOCOUTQ` with zero, so that a serial terminal's answer covers its whole buffer is taken from reading the Linux driver and has not been observed.
That Linux loses the interrupt is taken from reading its 8250 driver, and it has not been observed here.
Nothing was run on KVM: a checkpoint of a guest that floods its console, restored and forked, has still to show the console and the reconnect alive, and a restart asked for behind a full console has still to be classed as one.
