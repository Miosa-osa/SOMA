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

## Consequences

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
