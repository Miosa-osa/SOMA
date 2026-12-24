# 0110 - Virtio devices hold a frame, lock a ready queue, keep unread bytes and repeat an interrupt

Status: Proposed

## Context

Four rules of the virtio devices in `soma-kvm` changed while defects were fixed, and each changes what a guest driver or the host side can observe.
None was recorded.

- A network frame read from the backend was dropped when the guest's receive ring had no room for it.
- A driver could rewrite the size or the ring addresses of a queue that was already ready, after which the registers, and a snapshot taken from them, named rings the device did not use.
- A guest that dialed the control port again replaced the closed connection's endpoint, and the bytes the host had not yet read from it were lost.
- A capture's last drain completed chains with no worker left to signal them, and a restore carried that interrupt status with no edge behind it, so a restored guest could wait for an interrupt that never came.

## Decision

### A frame the ring cannot hold is kept

`crates/soma-kvm/src/virtio/devices/net.rs` and its `rx` module hold the rule.

- A validated frame that the receive ring could not hold stays in the device's buffer and is delivered first at the next opportunity.
  The backend is not read again until that frame is placed.
- Lowering the link, or resetting the device, discards a held frame, so nothing read before the gate closed is delivered after it reopens.
- A frame discarded that way is counted in `NetCounters::rx_dropped`.

### A ready queue is locked

`crates/soma-kvm/src/virtio/transport/write.rs` holds the rule.
A write to `QueueNum` or to any of the six ring address registers of a queue that is ready is refused as `TransportViolation::ConfigurationLocked`.
Before, the lock applied to feature and queue configuration after the lifecycle had locked it, and a ready queue could still be rewritten until then.

### A redial waits for the host to read

`crates/soma-kvm/src/virtio/devices/vsock/tx.rs` holds the rule.

- A connection request to the control port is refused with a reset while the endpoint of the closed connection still holds bytes the host has not read.
- An armed stream port accepts one connection, and a second request to it is refused with a reset even after the guest closed the first.

### A worker repeats an unacknowledged interrupt

`crates/soma-kvm/src/x86_64/event_loop/worker.rs` holds the rule.
A device thread that starts, or starts again after a restore, raises the interrupt line of every device whose `InterruptStatus` is not zero.
A repeated virtio-mmio interrupt makes the guest read `InterruptStatus` again and nothing else.

## Consequences

- A burst that fills the receive ring delays frames instead of losing them, and the backend's own queue absorbs what is not read.
- `rx_dropped` now counts frames discarded by a lowered link or a reset, so it is not comparable with a count taken before this change.
- A driver that rewrites a ready queue is in violation; the Linux driver of the guest kernels in use was not observed to do so, and that was not checked on a host.
- A guest agent that redials the control port before the host has read the previous connection's bytes is reset and must dial again.
- A guest can see one interrupt more than the device completed work for, after a start or a restore.
- None of these changes the snapshot format or the machine contract.

## Upgrade and rollback

These rules hold no state shared between two builds.
A machine runs under the rules of the process that holds it, from its start or its restore to its end.
A snapshot captured under either build restores under the other, because nothing in the captured state changed; that follows from the code and was not exercised.

## Evidence

The authors of the changes reported these tests as passing.
They drive the devices in memory, with no guest and no `/dev/kvm`.

- `a_held_frame_discarded_by_a_lowered_link_is_counted_as_dropped` covers the counter for a lowered link; the reset path shares the helper and has no test of its own.
- `queue_selection_and_geometry_are_bounded_and_locked_after_driver_ok` covers the locked queue.
- `a_redial_waits_for_the_host_to_read_what_the_closed_connection_left` and `an_armed_port_accepts_once_even_after_the_guest_closes_its_connection` cover the vsock rules.

No test covers the repeated interrupt, and the run loop that consumes the pause kick after an aborted checkpoint has tests of its primitives only, because it needs a real vCPU.
The author of this record did not rerun the tests.
Nothing was run on KVM, and no guest driver was observed against these rules.
