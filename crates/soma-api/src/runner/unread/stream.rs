//! One streamed answer's way into its tenant's account, and the pace its reader is held to.

use std::{sync::Arc, time::Duration};

use tokio::sync::Semaphore;

use super::{Account, PIECE_COST, READ_AHEAD_BYTES, Room, patience::Patience};
use crate::runner::limits::STREAM_STALL_TIMEOUT;

/// What one stream may always have on its way, whatever the rest of its tenant holds, and the
/// longest piece it then goes on in.
pub(crate) const OWN_STREAM_BYTES: usize = 256 * 1024;
/// The same for the events of a command. All of its output together has one time limit to reach its
/// reader in, which the tenant's other clients must not use up, and is 1 MiB of text at the most.
pub(crate) const OWN_COMMAND_BYTES: usize = 4 * 1024 * 1024;
/// The unit a stream's own allowance is counted in.
const UNIT: usize = 1024;

/// One streamed answer's way into its tenant's account.
#[derive(Clone, Debug)]
pub struct Stream {
    account: Account,
    own: Arc<Semaphore>,
    patience: Arc<Patience>,
}

impl Account {
    /// A streamed answer that may have `own` bytes on its way whatever its tenant holds.
    pub(crate) fn stream(&self, own: usize) -> Stream {
        // One unit more than that, for the cost of a piece as long as the allowance.
        Stream {
            account: self.clone(),
            own: Arc::new(Semaphore::new(own / UNIT + PIECE_COST / UNIT)),
            patience: Arc::new(Patience::new(STREAM_STALL_TIMEOUT)),
        }
    }
}

impl Stream {
    /// The only stream of a tenant nothing else is held for.
    #[cfg(test)]
    pub(crate) fn alone() -> Self {
        let unread = Arc::new(super::Unread::default());
        unread.account("t-1").stream(OWN_STREAM_BYTES)
    }

    /// This stream, for a reader that may keep it waiting for `stall` over each
    /// [`patience::PIECE`] it takes.
    pub(crate) fn held_to(mut self, stall: Duration) -> Self {
        self.patience = Arc::new(Patience::new(stall));
        self
    }

    /// Waits for the reader in `wait`, or answers `None` when it no longer reads at the pace it is
    /// held to: [`STREAM_STALL_TIMEOUT`] of waiting for each [`patience::PIECE`] it takes, whatever
    /// the length of the pieces and however many of them were on their way.
    pub(crate) async fn waiting<T>(&self, wait: impl Future<Output = T>) -> Option<T> {
        self.patience.spend(wait).await
    }

    /// Room for the stream's next piece, and how long that piece may be: `wanted` while the tenant
    /// has room to read ahead, and otherwise at most [`OWN_STREAM_BYTES`], once enough of what the
    /// stream had on its way like that has been let go.
    pub(crate) async fn next(&self, wanted: usize) -> (usize, Room) {
        let of_reader = |mut room: Room| {
            room.reader = Some(Arc::clone(&self.patience));
            room
        };
        let ahead = || {
            let counted = wanted.saturating_add(PIECE_COST);
            let added = self.account.add(counted, READ_AHEAD_BYTES);
            added.then(|| of_reader(self.account.room(wanted)))
        };
        if let Some(room) = ahead() {
            return (wanted, room);
        }
        let bytes = wanted.min(OWN_STREAM_BYTES);
        let units = u32::try_from((bytes + PIECE_COST).div_ceil(UNIT)).unwrap_or(u32::MAX);
        // The semaphore is never closed, so this always has a permit.
        let own = Arc::clone(&self.own).acquire_many_owned(units).await.ok();
        if let Some(room) = ahead() {
            return (wanted, room);
        }
        let mut room = of_reader(self.account.owe(bytes));
        room.own = own;
        (bytes, room)
    }
}
