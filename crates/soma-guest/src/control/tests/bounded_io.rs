//! Bounded bidirectional byte pipe simulating a guest-to-host vsock TX buffer cap.

use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Instant,
};

use crate::{ControlIo, HostControlIo};

struct PipeState {
    bytes: VecDeque<u8>,
    capacity: usize,
    poisoned: bool,
}

struct BoundedPipe {
    state: Mutex<PipeState>,
    changed: Condvar,
}

impl BoundedPipe {
    fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PipeState {
                bytes: VecDeque::new(),
                capacity,
                poisoned: false,
            }),
            changed: Condvar::new(),
        })
    }

    fn wait_once<'a>(
        &self,
        state: MutexGuard<'a, PipeState>,
        deadline: Instant,
    ) -> Result<(MutexGuard<'a, PipeState>, bool), ()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok((state, true));
        }
        let (guard, waited) = self
            .changed
            .wait_timeout(state, remaining)
            .map_err(|_| ())?;
        Ok((guard, waited.timed_out()))
    }

    fn write_all(&self, mut data: &[u8], deadline: Instant) -> Result<(), ()> {
        let mut state = self.state.lock().map_err(|_| ())?;
        while !data.is_empty() {
            if state.poisoned {
                return Err(());
            }
            let room = state.capacity.saturating_sub(state.bytes.len());
            if room > 0 {
                let take = room.min(data.len());
                state.bytes.extend(&data[..take]);
                data = &data[take..];
                self.changed.notify_all();
                continue;
            }
            let (guard, timed_out) = self.wait_once(state, deadline)?;
            state = guard;
            if timed_out && state.bytes.len() >= state.capacity {
                return Err(());
            }
        }
        Ok(())
    }

    fn read_exact(&self, dst: &mut [u8], deadline: Instant) -> Result<(), ()> {
        let mut filled = 0;
        let mut state = self.state.lock().map_err(|_| ())?;
        while filled < dst.len() {
            if !state.bytes.is_empty() {
                while filled < dst.len() {
                    let Some(byte) = state.bytes.pop_front() else {
                        break;
                    };
                    dst[filled] = byte;
                    filled += 1;
                }
                self.changed.notify_all();
                continue;
            }
            if state.poisoned {
                return Err(());
            }
            let (guard, timed_out) = self.wait_once(state, deadline)?;
            state = guard;
            if timed_out && state.bytes.is_empty() {
                return Err(());
            }
        }
        Ok(())
    }

    fn await_input(&self, deadline: Instant) -> Result<bool, ()> {
        let mut state = self.state.lock().map_err(|_| ())?;
        loop {
            if !state.bytes.is_empty() {
                return Ok(true);
            }
            if state.poisoned {
                return Err(());
            }
            let (guard, timed_out) = self.wait_once(state, deadline)?;
            state = guard;
            if timed_out && state.bytes.is_empty() {
                return Ok(false);
            }
        }
    }

    fn poison(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.poisoned = true;
            self.changed.notify_all();
        }
    }
}

pub(super) struct BoundedIo {
    incoming: Arc<BoundedPipe>,
    outgoing: Arc<BoundedPipe>,
}

impl ControlIo for BoundedIo {
    type Error = ();

    fn read_exact(&mut self, dst: &mut [u8], deadline: Instant) -> Result<(), ()> {
        self.incoming.read_exact(dst, deadline)
    }

    fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> Result<(), ()> {
        self.outgoing.write_all(bytes, deadline)
    }

    fn poison(&mut self) {
        self.outgoing.poison();
    }
}

impl HostControlIo for BoundedIo {
    fn commit_repair(&mut self, _deadline: Instant) -> Result<(), ()> {
        Ok(())
    }

    fn await_input(&mut self, deadline: Instant) -> Result<bool, ()> {
        self.incoming.await_input(deadline)
    }
}

pub(super) fn bounded_pair(guest_to_host_cap: usize) -> (BoundedIo, BoundedIo) {
    let host_to_guest = BoundedPipe::new(2 * 1024 * 1024);
    let guest_to_host = BoundedPipe::new(guest_to_host_cap);
    (
        BoundedIo {
            incoming: Arc::clone(&guest_to_host),
            outgoing: Arc::clone(&host_to_guest),
        },
        BoundedIo {
            incoming: host_to_guest,
            outgoing: guest_to_host,
        },
    )
}
