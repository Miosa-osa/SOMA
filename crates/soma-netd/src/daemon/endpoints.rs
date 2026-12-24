//! The host endpoints of published ports a previous broker process left translating.
//!
//! The kernel keeps a published port's translation across a broker restart, but the socket that
//! reserved its host endpoint ended with the process. A start binds each endpoint again and
//! holds it here until the bundle is released.
//!
//! An endpoint is given up on every release that is answered complete, whichever request wrote
//! the release record. A release whose record was written but could not be made durable is
//! answered incomplete, and its replay finds the record already there; tying the endpoint to
//! the request that wrote the record would leave the port bound for the life of the process.
//!
//! A bundle whose release was answered incomplete and never replayed is settled by the prune
//! pass instead: an endpoint whose record is released, or pruned, stands for no translation.
//!
//! An endpoint that could not be bound for want of a socket is starved: its translation is
//! live and its port is free. While any assignment is starved no claim that publishes a port is
//! taken, because the port it reserved could be that one, and a second translation would be
//! installed behind the first.
//!
//! An endpoint whose port was refused is contested: something else holds it now and can let go
//! at any time. It refuses no claim here, because the reservation that would be that endpoint
//! is refused where it is made, from the ports the ledger recorded.
//!
//! Every starved and contested assignment is bound again before each publishing claim and on
//! every prune pass, and is judged anew each time: bound, it is held; refused a socket, it is
//! starved; refused the port, it is contested. So both end by themselves, when descriptors are
//! available or the holder lets go, or when those bundles are released.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    Error, Ledger, PortReservation,
    recover::{Rebound, Reserve, left_unowned, rebind_one, rebind_publications},
};

use super::Slot;

/// Binds one host endpoint at the port its publication resolved.
pub(super) type Bind = fn(&soma::PortPublication, u16) -> Result<PortReservation, Error>;

/// What a start bound again, and what it could not find a socket for.
#[derive(Debug, Default)]
pub(super) struct Endpoints {
    held: BTreeMap<Slot, Vec<PortReservation>>,
    starved: BTreeSet<Slot>,
    contested: BTreeSet<Slot>,
    /// Set when the start could not read the ledger, so what is published is not known yet.
    unread: bool,
}

impl From<Rebound> for Endpoints {
    fn from(rebound: Rebound) -> Self {
        Self {
            held: rebound.held,
            starved: rebound.starved,
            contested: rebound.contested,
            unread: false,
        }
    }
}

impl Endpoints {
    /// The state of a start that could not read the ledger: nothing is held, and nothing is
    /// known to be safe to publish beside.
    pub(super) fn unread() -> Self {
        Self {
            unread: true,
            ..Self::default()
        }
    }

    /// Gives up everything held for a bundle whose release was answered complete.
    pub(super) fn released(&mut self, slot: Slot) {
        self.held.remove(&slot);
        self.starved.remove(&slot);
        self.contested.remove(&slot);
    }

    /// Gives up every endpoint whose bundle the ledger names as released or no longer names,
    /// and binds again what is still without an owner.
    ///
    /// A release record is written only once the bundle's translations are verified gone, and
    /// a record is pruned only once nothing in the kernel carries its name, so either way the
    /// endpoint stands for nothing. A slot the ledger could not be read for is kept.
    pub(super) fn settle(&mut self, ledger: &Ledger, reserve: Reserve<'_>) {
        let over = |slot: &Slot| match ledger.lookup(slot.0, slot.1) {
            Ok(entry) => entry.released,
            Err(error) => matches!(error, Error::NotAssigned),
        };
        self.held.retain(|slot, _| !over(slot));
        self.bind_unowned(ledger, reserve);
    }

    /// Binds again every assignment that is starved or contested, and judges each anew.
    fn bind_unowned(&mut self, ledger: &Ledger, reserve: Reserve<'_>) {
        let starved = std::mem::take(&mut self.starved);
        let contested = std::mem::take(&mut self.contested);
        for (slot, was_starved) in (starved.into_iter().map(|slot| (slot, true)))
            .chain(contested.into_iter().map(|slot| (slot, false)))
        {
            let entry = match ledger.lookup(slot.0, slot.1) {
                // Released or pruned: its translation is gone, so nothing is left to own.
                Ok(entry) if entry.released => continue,
                Err(Error::NotAssigned) => continue,
                Ok(entry) => entry,
                // Not known, so it stays what it was.
                Err(_) => {
                    let same = if was_starved {
                        &mut self.starved
                    } else {
                        &mut self.contested
                    };
                    same.insert(slot);
                    continue;
                }
            };
            match rebind_one(ledger, &entry.record, reserve) {
                Ok(held) => {
                    self.held.insert(slot, held);
                }
                Err(error) if left_unowned(&error) => {
                    self.starved.insert(slot);
                }
                Err(error) => {
                    if was_starved {
                        eprintln!(
                            "soma-netd: WARN: the published host ports of {} could not be reserved: {error}; they are tried again, and no claim is given a port their translations use",
                            slot.0.short_hex()
                        );
                    }
                    self.contested.insert(slot);
                }
            }
        }
    }

    /// Decides whether a claim that publishes a port may be taken now.
    ///
    /// Every starved or contested assignment the ledger still names as unreleased is bound
    /// again first, and a ledger the start could not read is read now.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidState`] while a published endpoint of a live bundle is free and
    /// has no owner, or the ledger read failure while what is published is still unknown.
    pub(super) fn admit_publishing(
        &mut self,
        ledger: &Ledger,
        reserve: Reserve<'_>,
    ) -> Result<(), Error> {
        if self.unread {
            let rebound = rebind_publications(ledger, reserve)?;
            self.held.extend(rebound.held);
            self.starved.extend(rebound.starved);
            self.contested.extend(rebound.contested);
            self.unread = false;
        } else {
            self.bind_unowned(ledger, reserve);
        }
        if self.starved.is_empty() {
            Ok(())
        } else {
            Err(Error::InvalidState("published endpoints unowned"))
        }
    }
}
