//! The budget every whole-read body is charged to, and one request's room in it.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The most body bytes held at once for requests whose body is read whole.
pub const MAX_BUFFERED_BODY_BYTES: usize = 256 * 1024 * 1024;
/// The most of that one tenant's requests may hold at once: room for one maximal JSON file write
/// and a few ordinary bodies beside it, and a quarter of the whole, so that no tenant can take
/// the budget from the others however many requests it opens.
pub const MAX_TENANT_BODY_BYTES: usize = MAX_BUFFERED_BODY_BYTES / 4;
/// The budget is counted in units of this many bytes.
const UNIT: usize = 1024;

/// The budget every whole-read body is charged to.
///
/// A body is charged as its bytes arrive, never for what its headers say it will be: room costs
/// the sender the bytes that fill it, so a request that declares a large body and sends nothing
/// holds nothing. Room that is not there is refused at once rather than waited for, so one
/// caller's bodies never spend another caller's time.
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
    fn grow(&mut self, bytes: usize) -> bool {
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
mod tests {
    use super::{Budget, MAX_BUFFERED_BODY_BYTES, MAX_TENANT_BODY_BYTES, Unkept};

    /// A body is charged for what arrived, so one that sends more than it declared is charged
    /// for all of it, and one that declared much and sent nothing is charged nothing.
    #[test]
    fn a_body_holds_exactly_the_room_of_the_bytes_kept() {
        let budget = Budget::new();
        let free = || budget.all.available_permits();
        let all = free();
        let mut room = budget.room(Some("t-1".to_owned()));
        let mut body = bytes::BytesMut::new();
        assert_eq!(free(), all, "nothing is held before a byte arrives");
        let piece = vec![7_u8; 64 * 1024];
        for _ in 0..4 {
            room.keep(&mut body, &piece, 256 * 1024).expect("kept");
        }
        assert_eq!(free(), all - 256);
        assert_eq!(
            room.keep(&mut body, &piece[..1], 256 * 1024),
            Err(Unkept::TooLarge)
        );
        assert_eq!((body.len(), free()), (256 * 1024, all - 256));

        let mut crowded = budget.room(Some("t-1".to_owned()));
        let mut second = bytes::BytesMut::new();
        let rest = vec![0_u8; MAX_TENANT_BODY_BYTES - 256 * 1024];
        crowded.keep(&mut second, &rest, usize::MAX).expect("kept");
        assert_eq!(
            crowded.keep(&mut second, &piece[..1], usize::MAX),
            Err(Unkept::NoRoom)
        );
        assert_eq!(second.len(), rest.len(), "a refused piece is not kept");
    }

    #[test]
    fn room_is_charged_as_bytes_arrive_and_given_back() {
        let budget = Budget::new();
        let mut room = budget.room(Some("t-1".to_owned()));
        assert_eq!(
            budget.all.available_permits(),
            MAX_BUFFERED_BODY_BYTES / 1024
        );
        assert!(room.grow(1));
        assert!(room.grow(1_023), "the same kilobyte");
        assert_eq!(
            budget.all.available_permits(),
            MAX_BUFFERED_BODY_BYTES / 1024 - 1
        );
        assert!(room.grow(4 * 1024 * 1024));
        drop(room);
        assert_eq!(
            budget.all.available_permits(),
            MAX_BUFFERED_BODY_BYTES / 1024
        );
        assert!(budget.lock().is_empty());
    }

    #[test]
    fn one_tenant_cannot_take_the_budget_from_the_others() {
        let budget = Budget::new();
        let mut greedy: Vec<_> = (0..8)
            .map(|_| budget.room(Some("t-1".to_owned())))
            .collect();
        let granted = greedy
            .iter_mut()
            .map(|room| room.grow(MAX_TENANT_BODY_BYTES / 4))
            .filter(|granted| *granted)
            .count();
        assert_eq!(granted, 4, "a tenant holds at most its share");
        let mut other = budget.room(Some("t-2".to_owned()));
        assert!(other.grow(MAX_TENANT_BODY_BYTES), "which leaves the rest");
        assert!(!other.grow(1), "and is refused at once past its own");
        greedy.truncate(3);
        assert!(
            budget.room(Some("t-1".to_owned())).grow(1024),
            "room a request gave back is there for the tenant's next"
        );
    }

    #[test]
    fn the_whole_budget_binds_whatever_the_shares_say() {
        let budget = Budget::new();
        let tenants = MAX_BUFFERED_BODY_BYTES / MAX_TENANT_BODY_BYTES;
        let _full: Vec<_> = (0..tenants)
            .map(|tenant| {
                let mut room = budget.room(Some(format!("t-{tenant}")));
                assert!(room.grow(MAX_TENANT_BODY_BYTES));
                room
            })
            .collect();
        assert!(!budget.room(Some("t-late".to_owned())).grow(1));
        assert!(
            !budget.room(None).grow(1),
            "and nobody without a tenant has any"
        );
    }
}
