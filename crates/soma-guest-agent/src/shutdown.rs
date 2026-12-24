//! Authenticated shutdown: refuse new work, kill children, sync, acknowledge, power off.
//!
//! New work is refused structurally because the typestate controller has already left
//! `Ready`, so no request loop can run after this function is entered.

use std::time::{Duration, Instant};

use soma_guest::{ControlIo, GuestControl};

use crate::{console, descendants, pid1};

/// Budget for delivering the single acknowledgement record, which starts once the flush is done.
pub const ACK_BUDGET: Duration = Duration::from_secs(5);

/// Terminates every child, flushes filesystems, acknowledges, and powers the machine off.
pub fn perform<I: ControlIo>(control: GuestControl<I>) -> ! {
    descendants::sweep_strays();
    pid1::reap_orphans();
    pid1::sync();
    match control.shutdown_ack(Instant::now() + ACK_BUDGET) {
        Ok(()) => console::report("shutdown acknowledged"),
        Err(error) => console::report(&format!("shutdown acknowledgement failed: {error}")),
    }
    pid1::poweroff()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sweep_and_the_acknowledgement_leave_the_flush_most_of_the_hosts_wait() {
        let around_the_flush = descendants::SWEEP_BUDGET + ACK_BUDGET;
        assert!(around_the_flush < soma_guest::FLUSH_BUDGET / 2);
    }
}
