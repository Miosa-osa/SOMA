//! The budgets request bodies are charged to, one for bodies read whole and one for uploads, and
//! one request's room in them.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The most body bytes held at once for requests whose body is read whole, and the most again for
/// uploads.
pub const MAX_BUFFERED_BODY_BYTES: usize = 256 * 1024 * 1024;
/// The most of that one tenant's requests may hold at once: room for one maximal JSON file write
/// and a few ordinary bodies beside it, and a quarter of the whole, so that no tenant can take
/// the budget from the others however many requests it opens.
pub const MAX_TENANT_BODY_BYTES: usize = MAX_BUFFERED_BODY_BYTES / 4;
/// The budget is counted in units of this many bytes.
const UNIT: usize = 1024;

/// The budget every whole-read body is charged to; uploads have one of their own.
///
/// A body is charged as its bytes arrive, never for what its headers say it will be: room costs
/// the sender the bytes that fill it, so a request that declares a large body and sends nothing
/// holds nothing. Room that is not there is refused at once rather than waited for, so one
/// caller's bodies never spend another caller's time. A whole-read body is then refused, and an
/// upload goes on in small pieces (`body::forward`, `Writing::append`).
#[derive(Debug)]
pub(in crate::runner::service) struct Budget {
    all: Arc<Semaphore>,
    /// The units each tenant holds; a tenant holding none has no entry.
    tenants: Mutex<HashMap<String, usize>>,
}

/// Room taken from the budget for one request's body; dropping it gives the room back.
#[derive(Debug)]
pub struct BodyRoom {
    budget: Arc<Budget>,
    /// Whose share the room is charged to. A request from no admitted tenant gets no room.
    tenant: Option<String>,
    bytes: usize,
    units: usize,
    held: Option<OwnedSemaphorePermit>,
}

impl BodyRoom {
    /// Takes room for `bytes` more of the body, or answers `false` when the budget or the
    /// tenant's share of it has none left. The bytes must not be kept when it does.
    #[must_use]
    pub(in crate::runner::service) fn grow(&mut self, bytes: usize) -> bool {
        let Some(tenant) = self.tenant.as_deref() else {
            return false;
        };
        let Some(total) = self.bytes.checked_add(bytes) else {
            return false;
        };
        let more = units(total).saturating_sub(self.units);
        if more > 0 {
            let Ok(wanted) = u32::try_from(more) else {
                return false;
            };
            if !self.budget.charge(tenant, more) {
                return false;
            }
            let Ok(taken) = Arc::clone(&self.budget.all).try_acquire_many_owned(wanted) else {
                self.budget.refund(tenant, more);
                return false;
            };
            match self.held.as_mut() {
                Some(held) => held.merge(taken),
                None => self.held = Some(taken),
            }
            self.units += more;
        }
        self.bytes = total;
        true
    }
}

/// Why a piece of a body was not kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unkept {
    /// The body is longer than its request may carry.
    TooLarge,
    /// The budget, or the tenant's share of it, is full.
    NoRoom,
}

impl BodyRoom {
    /// Empty room in the same share of the same budget.
    #[must_use]
    pub(in crate::runner::service) fn another(&self) -> Self {
        self.budget.room(self.tenant.clone())
    }

    /// Empty room in a budget nothing else is charged to.
    #[cfg(test)]
    pub(crate) fn alone() -> Self {
        Budget::new().room(Some("t-1".to_owned()))
    }

    /// `piece`, whose allocation holds room of its own in the same share for as long as any part
    /// of it is held.
    ///
    /// # Errors
    ///
    /// Gives `piece` back as it was when there is no room for it.
    pub(crate) fn attached(&self, piece: Bytes) -> Result<Bytes, Bytes> {
        let mut room = self.another();
        if room.grow(piece.len()) {
            Ok(Bytes::from_owner(Attached { piece, _room: room }))
        } else {
            Err(piece)
        }
    }

    /// Adds one arrived piece to `body`, which may hold `limit` bytes at most, taking its room
    /// first. This is the only way a whole-read body grows, on every transport, so what is held
    /// is what is charged whatever the request's headers declared.
    ///
    /// # Errors
    ///
    /// Returns why the piece was not kept; `body` is then as it was.
    pub fn keep(
        &mut self,
        body: &mut bytes::BytesMut,
        piece: &[u8],
        limit: usize,
    ) -> Result<(), Unkept> {
        if body.len().saturating_add(piece.len()) > limit {
            return Err(Unkept::TooLarge);
        }
        if !self.grow(piece.len()) {
            return Err(Unkept::NoRoom);
        }
        body.extend_from_slice(piece);
        Ok(())
    }
}

struct Attached {
    piece: Bytes,
    _room: BodyRoom,
}

impl AsRef<[u8]> for Attached {
    fn as_ref(&self) -> &[u8] {
        &self.piece
    }
}

impl Drop for BodyRoom {
    fn drop(&mut self) {
        if let Some(tenant) = self.tenant.as_deref() {
            self.budget.refund(tenant, self.units);
        }
    }
}

const fn units(bytes: usize) -> usize {
    bytes.div_ceil(UNIT)
}

impl Budget {
    pub(in crate::runner::service) fn new() -> Arc<Self> {
        Arc::new(Self {
            all: Arc::new(Semaphore::new(units(MAX_BUFFERED_BODY_BYTES))),
            tenants: Mutex::default(),
        })
    }

    /// Empty room charged to `tenant`'s share.
    pub(in crate::runner::service) fn room(self: &Arc<Self>, tenant: Option<String>) -> BodyRoom {
        BodyRoom {
            budget: Arc::clone(self),
            tenant,
            bytes: 0,
            units: 0,
            held: None,
        }
    }

    fn charge(&self, tenant: &str, more: usize) -> bool {
        let mut tenants = self.lock();
        let held = tenants.get(tenant).copied().unwrap_or(0);
        let within = held
            .checked_add(more)
            .is_some_and(|held| held <= units(MAX_TENANT_BODY_BYTES));
        if within {
            tenants.insert(tenant.to_owned(), held + more);
        }
        within
    }

    fn refund(&self, tenant: &str, units: usize) {
        let mut tenants = self.lock();
        if let Some(held) = tenants.get_mut(tenant) {
            *held = held.saturating_sub(units);
            if *held == 0 {
                tenants.remove(tenant);
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.tenants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
