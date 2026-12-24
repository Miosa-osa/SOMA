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
//! installed behind the first. Each such claim first tries the starved assignments again, and
//! each is judged as the start judged it: bound, it is held; refused a socket again, it stays
//! starved; refused the port, because another process took it in the meantime, it is reported
//! and no longer starved, since no later claim can reserve that port either. So the refusal
//! ends by itself once descriptors are available, or when those bundles are released.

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
    /// Set when the start could not read the ledger, so what is published is not known yet.
    unread: bool,
}

impl From<Rebound> for Endpoints {
    fn from(rebound: Rebound) -> Self {
        Self {
            held: rebound.held,
            starved: rebound.starved,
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
    }

    /// Gives up every endpoint whose bundle the ledger names as released or no longer names.
    ///
    /// A release record is written only once the bundle's translations are verified gone, and
    /// a record is pruned only once nothing in the kernel carries its name, so either way the
    /// endpoint stands for nothing. A slot the ledger could not be read for is kept.
    pub(super) fn settle(&mut self, ledger: &Ledger) {
        let over = |slot: &Slot| match ledger.lookup(slot.0, slot.1) {
            Ok(entry) => entry.released,
            Err(error) => matches!(error, Error::NotAssigned),
        };
        self.held.retain(|slot, _| !over(slot));
        self.starved.retain(|slot| !over(slot));
    }

    /// Decides whether a claim that publishes a port may be taken now.
    ///
    /// Every starved assignment the ledger still names as unreleased is bound again first, and
    /// a ledger the start could not read is read now. A starved endpoint another process has
    /// taken since is no longer starved, exactly as one found taken at the start never was.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidState`] while a published endpoint of a live bundle has no owner,
    /// or the ledger read failure while what is published is still unknown.
    pub(super) fn admit_publishing(
        &mut self,
        ledger: &Ledger,
        reserve: Reserve<'_>,
    ) -> Result<(), Error> {
        if self.unread {
            let rebound = rebind_publications(ledger, reserve)?;
            self.held.extend(rebound.held);
            self.starved.extend(rebound.starved);
            self.unread = false;
        }
        let starved = std::mem::take(&mut self.starved);
        for slot in starved {
            match ledger.lookup(slot.0, slot.1) {
                // Released or pruned: its translation is gone, so nothing is left to own.
                Ok(entry) if entry.released => {}
                Err(Error::NotAssigned) => {}
                Ok(entry) => match rebind_one(ledger, &entry.record, reserve) {
                    Ok(held) => {
                        self.held.insert(slot, held);
                    }
                    Err(error) if left_unowned(&error) => {
                        self.starved.insert(slot);
                    }
                    Err(error) => eprintln!(
                        "soma-netd: WARN: the published host ports of {} could not be reserved: {error}; their translations stay in the kernel without an owner until that bundle is released",
                        slot.0.short_hex()
                    ),
                },
                Err(_) => {
                    self.starved.insert(slot);
                }
            }
        }
        if self.starved.is_empty() {
            Ok(())
        } else {
            Err(Error::InvalidState("published endpoints unowned"))
        }
    }
}
