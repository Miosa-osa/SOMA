//! The addresses and conntrack zones every bundle draws from.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    BundleId, Cidr, CleanupGeneration, ConntrackZone, Error, InstanceId, Ipam, LeasePair,
    OperationId, link,
};

/// The bundle each Instance and Launch operation held when this process started.
type Earlier = BTreeMap<(InstanceId, OperationId), (BundleId, CleanupGeneration)>;

/// The lease and conntrack-zone counters, behind one lock so concurrent preparation cannot
/// hand two bundles the same addresses.
#[derive(Debug)]
pub(super) struct Allocator {
    ipam: Ipam,
    next_zone: u16,
    free_zones: Vec<u16>,
    /// Whether what the ledger still names as assigned was taken out of circulation.
    reserved: bool,
    /// Whose those were. A bundle this process assigns is never added.
    earlier: Earlier,
}

impl Allocator {
    /// An allocator over `ipam` whose first conntrack zone is 1.
    pub(super) fn new(ipam: Ipam) -> Self {
        Self {
            ipam,
            next_zone: 1,
            free_zones: Vec::new(),
            reserved: false,
            earlier: Earlier::new(),
        }
    }

    /// Takes one lease pair no link routes yet and one conntrack zone, or neither.
    ///
    /// Each free index is looked at once at most, and one that is `routed` goes behind the others.
    fn take(&mut self, routed: &BTreeSet<Cidr>) -> Result<(LeasePair, ConntrackZone), Error> {
        let held = |pair: LeasePair| {
            routed.contains(&pair.guest.cidr()) || routed.contains(&pair.transit.cidr())
        };
        let mut passed_over = Vec::new();
        let found = loop {
            match self.ipam.allocate() {
                Ok(pair) if held(pair) => {
                    passed_over.push(pair.guest.index());
                }
                found => break found,
            }
        };
        for index in passed_over {
            self.ipam.set_aside(index);
        }
        let leases = found?;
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
    fn set_aside(&mut self, lease_index: u32, zone: ConntrackZone) {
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
            let passed = self.next_zone..=highest;
            self.free_zones
                .extend(passed.filter(|zone| !zones.contains(zone)));
            // The last zone is never handed out, so a counter that reached it is exhausted.
            self.next_zone = self.next_zone.max(highest.saturating_add(1));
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

    /// The bundle a previous process assigned to this Instance and operation, released since or
    /// not.
    ///
    /// # Errors
    ///
    /// Returns the ledger's read failure while no read of it has succeeded yet.
    pub(crate) fn assigned_before(
        &self,
        identity: (InstanceId, OperationId),
    ) -> Result<Option<(BundleId, CleanupGeneration)>, Error> {
        let mut allocator = self
            .allocator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !allocator.reserved {
            self.reserve_into(&mut allocator)?;
        }
        Ok(allocator.earlier.get(&identity).copied())
    }

    /// Hands back the addresses and zone of a bundle that could not be built and is verified gone.
    pub(super) fn set_aside(&self, leases: LeasePair, zone: ConntrackZone) {
        self.allocator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_aside(leases.guest.index(), zone);
    }

    fn reserve_into(&self, allocator: &mut Allocator) -> Result<usize, Error> {
        let mut leases = BTreeSet::new();
        let mut zones = BTreeSet::new();
        let mut earlier = Earlier::new();
        for record in self.ledger.unreleased()? {
            leases.insert(record.lease_index);
            zones.insert(record.zone.get());
            let slot = (record.bundle, record.generation);
            earlier.insert((record.instance, record.operation), slot);
        }
        allocator.earlier = earlier;
        allocator.reserve(&leases, &zones);
        Ok(leases.len())
    }

    /// Takes the addresses and zone of one new bundle.
    ///
    /// Nothing is handed out before the ledger's assigned bundles are reserved. A broker whose
    /// start could not read the ledger reads it again here, and until that succeeds every
    /// bundle is refused: an index or zone a live bundle holds could otherwise be given twice.
    ///
    /// A prepared bundle of a previous process is in no record and holds its addresses until a
    /// start has reaped it, so an index the host already routes to some link is passed over. The
    /// routes are read before the lock: one added since is of a bundle that holds its own index.
    ///
    /// # Errors
    ///
    /// Returns the ledger's or the route table's read failure, or the allocator's refusal.
    pub(super) fn take_leases(&self) -> Result<(LeasePair, ConntrackZone), Error> {
        let routed = link::routed_leases()?;
        let mut allocator = self
            .allocator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !allocator.reserved {
            self.reserve_into(&mut allocator)?;
        }
        allocator.take(&routed)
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
            unbuilt: std::sync::Mutex::default(),
            connect_ports: crate::connect::ConnectPorts::default(),
        }
    }
}

#[cfg(test)]
mod tests;
