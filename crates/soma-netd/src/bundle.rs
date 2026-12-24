//! Sterile bundle preparation and atomic Instance assignment.
//!
//! `prepare` builds a namespace, a down TAP with the gateway address, a down veth pair whose
//! peer already sits in the namespace, the host zone and masquerade table, a fully denied
//! sandbox ruleset, and forwarding off.
//! `assign` records ownership in the ledger before it re-renders the ruleset for the admitted
//! intent, reserves ports, and produces the exact launch-page values.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use soma_guest::{ActivationChallenge, LaunchNetwork};

use crate::connect::ConnectPorts;
use crate::{
    AssignmentRecord, BundleId, CleanupGeneration, ConntrackZone, DnsPlan, Error, InstanceId, Ipam,
    Ledger, NetworkIntent, NetworkProfile, OperationId, PortReservation, PublishedPort,
    RecordOutcome, SandboxRuleset, Step, ingress, namespace::NetNamespace, nft, sysctl,
};

mod allocator;
mod egress;
pub(crate) use egress::CHANGE_CEILING;
pub use egress::EgressChange;
pub(crate) use recovered::Recovered;
mod prepare;
pub(crate) use prepare::roll_back;
mod recovered;
mod rollback;
mod types;

use allocator::Allocator;
pub(crate) use rollback::Unbuilt;

impl Broker {
    /// Replaces the guest ports [`Broker::connect_guest`] may dial.
    #[must_use]
    pub fn with_connect_ports(mut self, ports: ConnectPorts) -> Self {
        self.connect_ports = ports;
        self
    }

    pub(crate) const fn connect_ports(&self) -> &ConnectPorts {
        &self.connect_ports
    }
}

pub use types::{AssignFailure, Assigned, SterileBundle};

struct AssignedParts {
    record: AssignmentRecord,
    launch: LaunchNetwork,
    reservations: Vec<PortReservation>,
    published: Vec<PublishedPort>,
    activation: ActivationChallenge,
}

/// The broker state shared by every bundle operation.
#[derive(Debug)]
pub struct Broker {
    profile: NetworkProfile,
    ns_dir: PathBuf,
    ledger: Ledger,
    generation: CleanupGeneration,
    allocator: Mutex<Allocator>,
    /// The bundles whose rollback is not complete.
    unbuilt: Mutex<Vec<Unbuilt>>,
    prewarm: NetworkIntent,
    connect_ports: ConnectPorts,
}

impl Broker {
    /// Opens the broker over one state directory after proving namespace privilege.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MissingPrivilege`] without `CAP_NET_ADMIN`, or a ledger or IPAM error.
    pub fn open(
        profile: NetworkProfile,
        state_dir: &Path,
        generation: CleanupGeneration,
        limit: u32,
    ) -> Result<Self, Error> {
        NetNamespace::probe_privilege()?;
        let ledger = Ledger::open(&state_dir.join("ledger"))?;
        let ipam = Ipam::new(
            profile.leases().clone(),
            profile.transit().clone(),
            generation,
            limit,
        )?;
        let prewarm = NetworkIntent::default_egress(&profile);
        Ok(Self {
            profile,
            ns_dir: state_dir.join("ns"),
            ledger,
            generation,
            allocator: Mutex::new(Allocator::new(ipam)),
            unbuilt: Mutex::default(),
            prewarm,
            connect_ports: ConnectPorts::default(),
        })
    }

    /// Returns the served profile.
    #[must_use]
    pub const fn profile(&self) -> &NetworkProfile {
        &self.profile
    }

    /// Refuses an intent that was admitted under another profile than the served one, unless
    /// `owner` was given exactly that intent for this Instance before.
    ///
    /// A sandbox whose guest restarts itself is claimed for by a machine host that keeps the
    /// profile it was started with, and refusing it would end a sandbox that was served. Its
    /// rules are rendered with the ranges protected now, which are dropped before any accept.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidProfile`] when the two digests differ.
    pub(crate) fn admits(
        &self,
        instance: InstanceId,
        owner: u32,
        intent: &NetworkIntent,
    ) -> Result<(), Error> {
        if intent.profile() == self.prewarm.profile() || self.ledger.gave(instance, owner, intent) {
            return Ok(());
        }
        Err(Error::InvalidProfile("not the one this broker serves"))
    }

    /// Returns the ledger.
    #[must_use]
    pub const fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Returns the namespace pin directory.
    #[must_use]
    pub fn namespace_dir(&self) -> &Path {
        &self.ns_dir
    }

    /// Returns the current cleanup generation.
    #[must_use]
    pub const fn generation(&self) -> CleanupGeneration {
        self.generation
    }

    /// The intent every prepared bundle's ruleset is already rendered for.
    ///
    /// A claim whose admitted intent renders to the same ruleset skips the kernel commit that
    /// otherwise dominates assignment.
    #[must_use]
    pub const fn prewarm_intent(&self) -> &NetworkIntent {
        &self.prewarm
    }

    /// Hands a verified-released bundle's lease index and conntrack zone back for reuse.
    ///
    /// Only a release whose live inspection found nothing owned may call this, because the next
    /// holder is given the same addresses and zone.
    pub fn recycle(&self, lease_index: u32, zone: ConntrackZone) {
        self.allocator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recycle(lease_index, zone);
    }

    /// Prepares one sterile bundle; any failure tears down what was built, and what that leaves
    /// is tried again while the daemon serves.
    ///
    /// Addresses a link of the host already routes, such as those of a bundle a previous process
    /// left behind, are passed over.
    ///
    /// # Errors
    ///
    /// Returns the first typed failure after rollback.
    pub fn prepare(&self, id: BundleId) -> Result<SterileBundle, Error> {
        let (leases, zone) = self.take_leases()?;
        prepare::attempt(self, id, leases, zone)
    }

    /// Atomically assigns one sterile bundle to an Instance.
    ///
    /// `claim` is the guest vsock CID and the kernel-derived user identity of the control peer
    /// making the claim; the identity is recorded durably, so a release after a broker restart
    /// is still bound to the peer that claimed the bundle.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidProfile`] for an intent admitted under another profile, a ledger
    /// conflict or a replay mismatch, each before any kernel change, or the first typed failure
    /// afterwards, together with the bundle so the caller can release it.
    pub fn assign(
        &self,
        bundle: SterileBundle,
        instance: InstanceId,
        operation: OperationId,
        intent: &NetworkIntent,
        claim: (u32, u32),
    ) -> Result<Assigned, AssignFailure> {
        match self.try_assign(&bundle, instance, operation, intent, claim) {
            Ok(parts) => Ok(Assigned {
                bundle,
                current: intent.clone(),
                record: parts.record,
                launch: parts.launch,
                reservations: parts.reservations,
                published: parts.published,
                activation: Some(parts.activation),
                activated: None,
                active: false,
            }),
            Err(error) => Err(AssignFailure {
                bundle: Box::new(bundle),
                error,
            }),
        }
    }

    fn try_assign(
        &self,
        bundle: &SterileBundle,
        instance: InstanceId,
        operation: OperationId,
        intent: &NetworkIntent,
        claim: (u32, u32),
    ) -> Result<AssignedParts, Error> {
        let (vsock_cid, owner) = claim;
        self.admits(instance, owner, intent)?;
        let time_sample_nanos = now_nanos()?;
        let mut record = AssignmentRecord {
            bundle: bundle.id,
            generation: bundle.generation,
            instance,
            operation,
            owner,
            profile: self.profile.digest(),
            intent_digest: intent.digest(),
            guest_mac: bundle.macs.guest,
            lease_index: bundle.leases.guest.index(),
            transit_index: bundle.leases.transit.index(),
            zone: bundle.zone,
            vsock_cid,
            time_sample_nanos,
            intent: intent.clone(),
        };
        match self.ledger.record_assignment(&record)? {
            RecordOutcome::Recorded => {}
            RecordOutcome::Replayed => {
                record = self.ledger.lookup(bundle.id, bundle.generation)?.record;
            }
        }
        // The host endpoints are taken before any ruleset changes, so a port already owned by
        // something else fails the assignment while the sandbox is still denied.
        let reservations = self.reserve_recorded((bundle.id, bundle.generation), intent)?;
        let published = ingress::publish_all(&reservations, bundle.leases.guest.guest())?;
        let ruleset = SandboxRuleset {
            names: &bundle.names,
            lease: bundle.leases.guest,
            guest_mac: bundle.macs.guest,
            intent,
            protected: self.profile.protected(),
            published: &published,
            connect_ports: self.connect_ports.ranges(),
        }
        .render();
        // A bundle is prepared with the ruleset for the default intent already committed, so the
        // common claim has nothing to commit. The kernel commit waits out an RCU grace period,
        // which is the largest single cost on the request path, so it runs only when this
        // intent renders to something the namespace does not already hold.
        if prepare::ruleset_digest(&ruleset) != bundle.ruleset {
            bundle.namespace.within(move || nft::apply(&ruleset))?;
        }
        // A bundle claimed with no egress is one whose egress may be opened later, so a flow the
        // guest opened in an earlier window must not come back as "established" in a later one.
        // The setting is written after the ruleset is committed, which is when the namespace's
        // conntrack exists, and a bundle that cannot take it is refused rather than served.
        if !intent.egress().forwards() {
            bundle.namespace.within(|| sysctl::set_tcp_loose(false))?;
        }
        let dns = DnsPlan::from_intent(intent, bundle.leases.guest.host());
        let launch = LaunchNetwork::new(
            record.vsock_cid,
            record.generation.get(),
            record.guest_mac,
            bundle.leases.guest.guest().octets(),
            bundle.leases.guest.prefix_length(),
            bundle.leases.guest.host().octets(),
            dns.launch_resolver().octets(),
            record.time_sample_nanos,
        )
        .map_err(|_| Error::InvalidState("launch network"))?;
        let activation =
            ActivationChallenge::generate().map_err(|_| Error::InvalidState("activation"))?;
        Ok(AssignedParts {
            record,
            launch,
            reservations,
            published,
            activation,
        })
    }
}

fn now_nanos() -> Result<u64, Error> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Kernel {
            step: Step::Clock,
            errno: 0,
        })?;
    u64::try_from(elapsed.as_nanos())
        .ok()
        .filter(|nanos| *nanos != 0)
        .ok_or(Error::Kernel {
            step: Step::Clock,
            errno: 0,
        })
}
