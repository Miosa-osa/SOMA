//! What the runner holds of the answers its clients have not taken yet, counted for each tenant.
//!
//! An answer is counted by its allocation and not by its request: a [`Room`] travels inside the
//! [`Bytes`] it was taken for (`Room::keep`), through every queue of this process, of `hyper`,
//! of `h2` and of `quinn`, and is given back when the last of them lets the allocation go. So it
//! does not matter which of them a client that reads nothing leaves the answer in, nor that the
//! call that produced it has long ended and given back its place.
//!
//! Every allocation counts 1 KiB (`PIECE_COST`) beside its length, for what keeping it takes, so an
//! answer in pieces of a few bytes is not counted for less than it is.
//!
//! A tenant that holds its share is refused its next call that would add to it before anything is
//! done for it (`service/length.rs` says which calls add to which of a tenant's two shares), and an answer already made is always counted, never dropped: the
//! command it tells of has run. Reads
//! ahead of a client are the one thing made for no other reason than room, so they take at most
//! half of the share, and a stream that finds none goes on in small pieces, one after the other,
//! instead of waiting for what the tenant's other clients read.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use bytes::Bytes;
use tokio::sync::OwnedSemaphorePermit;

mod patience;
mod stream;

use patience::Patience;
pub(crate) use stream::{OWN_COMMAND_BYTES, OWN_STREAM_BYTES, Stream};

/// What one tenant's unread answers may come to in one table before its next call that would add
/// to it is refused: three of the largest JSON file reads. One answer more may be held, and what its calls then running produce.
pub const MAX_TENANT_ANSWER_BYTES: usize = 128 * 1024 * 1024;
/// How much of that its streams may read ahead into.
const READ_AHEAD_BYTES: usize = MAX_TENANT_ANSWER_BYTES / 2;
/// What one allocation counts beside its length: its own bookkeeping, and a transport's entry for
/// it. An estimate from the types that are kept, on the high side.
pub(crate) const PIECE_COST: usize = 1024;

/// The unread answers of every tenant; a tenant with none has no entry.
#[derive(Debug, Default)]
pub struct Unread(Mutex<HashMap<Arc<str>, usize>>);

/// One tenant's unread answers.
#[derive(Clone, Debug)]
pub struct Account {
    all: Arc<Unread>,
    tenant: Arc<str>,
}

/// Room taken in an account; dropping it gives the room back.
#[derive(Debug)]
pub struct Room {
    account: Account,
    bytes: usize,
    /// The stream's own allowance this was taken from, given back with it.
    own: Option<OwnedSemaphorePermit>,
    /// The stream whose reader has taken these bytes once they are let go.
    reader: Option<Arc<Patience>>,
}

impl Unread {
    pub(crate) fn account(self: &Arc<Self>, tenant: &str) -> Account {
        Account {
            all: Arc::clone(self),
            tenant: tenant.into(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Arc<str>, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Account {
    /// Whether the tenant holds its share, and so asks for nothing long until it has read.
    pub(crate) fn full(&self) -> bool {
        self.held() >= MAX_TENANT_ANSWER_BYTES
    }

    pub(crate) fn held(&self) -> usize {
        self.all.lock().get(&self.tenant).copied().unwrap_or(0)
    }

    /// Adds `bytes` if the tenant holds less than `below`. The look and the addition are one, so
    /// however many ask at once, only one of them takes the tenant past it.
    fn add(&self, bytes: usize, below: usize) -> bool {
        let mut all = self.all.lock();
        let held = all.get(&self.tenant).copied().unwrap_or(0);
        if held >= below {
            return false;
        }
        if bytes > 0 {
            all.insert(Arc::clone(&self.tenant), held.saturating_add(bytes));
        }
        true
    }

    fn subtract(&self, bytes: usize) {
        let mut all = self.all.lock();
        if let Some(held) = all.get_mut(&self.tenant) {
            *held = held.saturating_sub(bytes);
            if *held == 0 {
                all.remove(&self.tenant);
            }
        }
    }

    /// Counts `bytes` that are already made, whatever the tenant holds.
    pub(crate) fn owe(&self, bytes: usize) -> Room {
        self.add(bytes.saturating_add(PIECE_COST), usize::MAX);
        self.room(bytes)
    }

    /// The room of one allocation of `bytes`, which have been added.
    fn room(&self, bytes: usize) -> Room {
        Room {
            account: self.clone(),
            bytes,
            own: None,
            reader: None,
        }
    }
}

impl Room {
    /// Takes room for `bytes` more, or answers `false` when the tenant already holds its share.
    #[must_use]
    pub(crate) fn grow(&mut self, bytes: usize) -> bool {
        let grown = self.account.add(bytes, MAX_TENANT_ANSWER_BYTES);
        if grown {
            self.bytes = self.bytes.saturating_add(bytes);
        }
        grown
    }

    /// Makes this room that of the `bytes` which were in fact produced.
    pub(crate) fn settle(&mut self, bytes: usize) {
        if bytes > self.bytes {
            self.account.add(bytes - self.bytes, usize::MAX);
        } else {
            self.account.subtract(self.bytes - bytes);
        }
        self.bytes = bytes;
    }

    /// `bytes`, whose allocation holds this room for as long as any part of it is held.
    pub(crate) fn keep(mut self, bytes: impl Into<Bytes>) -> Bytes {
        let bytes = bytes.into();
        self.settle(bytes.len());
        Bytes::from_owner(Kept { bytes, _room: self })
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let bytes = self.bytes.saturating_add(PIECE_COST);
        self.account.subtract(bytes);
        if let Some(reader) = &self.reader {
            reader.restore(bytes);
        }
    }
}

struct Kept {
    bytes: Bytes,
    _room: Room,
}

impl AsRef<[u8]> for Kept {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{MAX_TENANT_ANSWER_BYTES, OWN_STREAM_BYTES, PIECE_COST, READ_AHEAD_BYTES, Unread};

    #[tokio::test]
    async fn an_answer_is_counted_until_the_last_part_of_it_is_let_go() {
        let unread = Arc::new(Unread::default());
        let account = unread.account("t-1");
        let mut answer = account.owe(0).keep(vec![7_u8; 1_000]);
        let part = answer.split_to(10);
        drop(answer);
        assert_eq!(account.held(), 1_000 + PIECE_COST, "it is still whole");
        drop(part);
        assert!(unread.lock().is_empty());

        let mut room = account.owe(0);
        assert!(room.grow(MAX_TENANT_ANSWER_BYTES) && account.full());
        assert!(!account.owe(0).grow(1), "and its share is its share");
        assert!(!unread.account("t-2").full(), "of its own");
    }

    #[tokio::test]
    async fn a_stream_without_room_to_read_ahead_goes_on_one_small_piece_at_a_time() {
        const PIECE: usize = 4 * OWN_STREAM_BYTES;
        let unread = Arc::new(Unread::default());
        let account = unread.account("t-1");
        let stream = || account.stream(OWN_STREAM_BYTES);
        let (slow, late) = (stream(), stream());
        let mut ahead = Vec::new();
        while account.held() < READ_AHEAD_BYTES {
            ahead.push(slow.next(PIECE).await);
        }
        assert!(!account.full(), "read-ahead alone refuses nobody a call");

        let (length, first) = late.next(PIECE).await;
        assert_eq!(length, OWN_STREAM_BYTES);
        let mut second = std::pin::pin!(late.next(PIECE));
        let waits = std::future::poll_fn(|context| {
            std::task::Poll::Ready(second.as_mut().poll(context).is_pending())
        });
        assert!(waits.await, "its reader has the first piece to take");
        drop(first);
        assert_eq!(second.await.0, OWN_STREAM_BYTES);
        ahead.clear();
        assert_eq!(late.next(PIECE).await.0, PIECE);
    }
}
