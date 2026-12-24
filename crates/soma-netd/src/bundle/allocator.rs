//! The addresses and conntrack zones every bundle draws from.

use std::collections::BTreeSet;

use crate::{ConntrackZone, Error, Ipam, LeasePair};

/// The lease and conntrack-zone counters, behind one lock so concurrent preparation cannot
/// hand two bundles the same addresses.
#[derive(Debug)]
pub(super) struct Allocator {
    ipam: Ipam,
    next_zone: u16,
    free_zones: Vec<u16>,
    /// Whether what the ledger still names as assigned was taken out of circulation.
    reserved: bool,
}

impl Allocator {
    /// An allocator over `ipam` whose first conntrack zone is 1.
    pub(super) fn new(ipam: Ipam) -> Self {
        Self {
            ipam,
            next_zone: 1,
            free_zones: Vec::new(),
            reserved: false,
        }
    }

    /// Takes one lease pair and one conntrack zone, or neither.
    fn take(&mut self) -> Result<(LeasePair, ConntrackZone), Error> {
        let leases = self.ipam.allocate()?;
        let zone = if let Some(zone) = self.free_zones.pop() {
            zone
        } else if let Some(next) = self.next_zone.checked_add(1) {
            std::mem::replace(&mut self.next_zone, next)
        } else {
            self.ipam.recycle(leases.guest.index());
            return Err(Error::PoolExhausted);
        };
        Ok((leases, ConntrackZone::new(zone)?))
    }

    /// Makes a verified-released lease index and conntrack zone available again.
    pub(super) fn recycle(&mut self, lease_index: u32, zone: ConntrackZone) {
        self.ipam.recycle(lease_index);
        self.free_zone(zone);
    }

    /// Hands back what a bundle could not be built with; its index is used after every other.
    pub(super) fn set_aside(&mut self, lease_index: u32, zone: ConntrackZone) {
        self.ipam.set_aside(lease_index);
        self.free_zone(zone);
    }

    fn free_zone(&mut self, zone: ConntrackZone) {
        if zone.get() < self.next_zone && !self.free_zones.contains(&zone.get()) {
            self.free_zones.push(zone.get());
        }
    }
}

impl Allocator {
    /// Takes out of circulation the lease indices and zones a previous process left assigned.
    ///
    /// A starting broker counts from zero, but a bundle the ledger still names keeps its
    /// addresses, routes and zone in the kernel. Handing those out again made every new bundle
    /// fail with `EEXIST` on its route, and the failed index went straight back to the free list,
    /// so no claim could succeed again (SOMA#238). Run before any bundle is built.
    fn reserve(&mut self, leases: &BTreeSet<u32>, zones: &BTreeSet<u16>) {
        self.reserved = true;
        if let Some(&highest) = leases.last() {
            let mut taken = Vec::new();
            while let Ok(pair) = self.ipam.allocate() {
                let index = pair.guest.index();
                taken.push(index);
                if index >= highest {
                    break;
                }
            }
            for index in taken.into_iter().filter(|index| !leases.contains(index)) {
                self.ipam.recycle(index);
            }
        }
        if let Some(&highest) = zones.last() {
            while self.next_zone <= highest {
                if !zones.contains(&self.next_zone) {
                    self.free_zones.push(self.next_zone);
                }
                self.next_zone += 1;
            }
        }
    }
}

impl super::Broker {
    /// Reserves what every bundle the ledger still names as assigned holds, whatever cleanup
    /// generation recorded it, and answers how many it reserved.
    ///
    /// Addresses, routes and zones are derived from the lease index alone, so a bundle of an
    /// earlier generation holds them in the kernel exactly as one of this generation does.
    ///
    /// # Errors
    ///
    /// Returns the ledger's read failure; nothing is reserved then, and no bundle is given
    /// addresses until a later read succeeds.
    pub fn reserve_assigned(&self) -> Result<usize, Error> {
        let mut allocator = self
            .allocator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.reserve_into(&mut allocator)
    }

    /// Hands back what a bundle could not be built with.
    ///
    /// What stood in the way may be an object of a bundle not yet reaped that holds the same
    /// addresses, so every other index is tried before this one.
    pub(super) fn set_aside(&self, lease_index: u32, zone: ConntrackZone) {
        self.allocator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_aside(lease_index, zone);
    }

    fn reserve_into(&self, allocator: &mut Allocator) -> Result<usize, Error> {
        let mut leases = BTreeSet::new();
        let mut zones = BTreeSet::new();
        for record in self.ledger.unreleased()? {
            leases.insert(record.lease_index);
            zones.insert(record.zone.get());
        }
        allocator.reserve(&leases, &zones);
        Ok(leases.len())
    }

    /// Takes the addresses and zone of one new bundle.
    ///
    /// Nothing is handed out before the ledger's assigned bundles are reserved. A broker whose
    /// start could not read the ledger reads it again here, and until that succeeds every
    /// bundle is refused: an index or zone a live bundle holds could otherwise be given twice.
    ///
    /// # Errors
    ///
    /// Returns the ledger's read failure, or the allocator's refusal.
    pub(super) fn take_leases(&self) -> Result<(LeasePair, ConntrackZone), Error> {
        let mut allocator = self
            .allocator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !allocator.reserved {
            self.reserve_into(&mut allocator)?;
        }
        allocator.take()
    }
}

#[cfg(test)]
impl super::Broker {
    /// A broker over `state_dir` for tests that create no kernel object.
    ///
    /// [`Broker::open`] proves namespace privilege first, which an ordinary test run does not
    /// have; everything a test reaches through this one is the ledger and plain bookkeeping.
    pub(crate) fn for_test(state_dir: &std::path::Path) -> Self {
        let profile = crate::profile::tests::test_profile();
        let generation = crate::CleanupGeneration::new(1).expect("generation");
        let ipam = crate::Ipam::new(
            profile.leases().clone(),
            profile.transit().clone(),
            generation,
            16,
        )
        .expect("ipam");
        Self {
            prewarm: crate::NetworkIntent::default_egress(&profile),
            profile,
            ns_dir: state_dir.join("ns"),
            ledger: crate::Ledger::open(&state_dir.join("ledger")).expect("ledger"),
            generation,
            allocator: std::sync::Mutex::new(Allocator::new(ipam)),
            connect_ports: crate::connect::ConnectPorts::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::{CleanupGeneration, SubnetPlan};

    fn allocator() -> Allocator {
        let plan = |third| SubnetPlan::new(Ipv4Addr::new(10, third, 0, 0), 16).expect("plan");
        let generation = CleanupGeneration::new(2).expect("generation");
        Allocator::new(Ipam::new(plan(200), plan(201), generation, 64).expect("ipam"))
    }

    #[test]
    fn a_restarted_broker_never_hands_out_what_an_assigned_bundle_still_holds() {
        let mut allocator = allocator();
        let held_leases = BTreeSet::from([0, 3, 7]);
        let held_zones = BTreeSet::from([1, 4]);
        allocator.reserve(&held_leases, &held_zones);
        let mut leases = BTreeSet::new();
        let mut zones = BTreeSet::new();
        for _ in 0..20 {
            let (pair, zone) = allocator.take().expect("take");
            assert!(
                leases.insert(pair.guest.index()),
                "an index is handed out once"
            );
            zones.insert(zone.get());
        }
        assert!(leases.is_disjoint(&held_leases), "{leases:?}");
        assert!(zones.is_disjoint(&held_zones), "{zones:?}");
        assert!(
            leases.contains(&1) && leases.contains(&2),
            "free indices are still used"
        );
    }

    /// A start that cannot read the ledger knows no live lease, so it hands out none.
    #[test]
    fn no_bundle_is_given_addresses_until_the_assigned_ones_are_reserved() {
        let root = tempfile::tempdir().expect("state");
        let broker = crate::Broker::for_test(root.path());
        let unreadable = root.path().join("ledger").join("00-00000001.assigned");
        std::fs::write(&unreadable, b"not a record").expect("write");
        assert!(
            broker.reserve_assigned().is_err(),
            "the start cannot read it"
        );
        assert!(broker.take_leases().is_err(), "nothing is handed out");

        // The ledger can be read again, and names a bundle holding index 7 and zone 8.
        std::fs::remove_file(&unreadable).expect("remove");
        let live = crate::ledger::test_record(4, 33);
        broker.ledger().record_assignment(&live).expect("assigned");
        for _ in 0..12 {
            let (pair, zone) = broker.take_leases().expect("take");
            assert_ne!(pair.guest.index(), live.lease_index);
            assert_ne!(zone, live.zone);
        }
    }

    #[test]
    fn nothing_held_reserves_nothing() {
        let mut allocator = allocator();
        allocator.reserve(&BTreeSet::new(), &BTreeSet::new());
        let (pair, zone) = allocator.take().expect("take");
        assert_eq!((pair.guest.index(), zone.get()), (0, 1));
    }
}
