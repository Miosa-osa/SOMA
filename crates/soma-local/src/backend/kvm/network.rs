//! The network one Instance is given, from claim to release.
//!
//! A guest that can reach nothing and a guest whose network failed must never look alike, so
//! this has exactly two outcomes and no third. Either the request asked for no egress and the
//! Instance keeps the link-down placeholder device, which is stated as a fact rather than
//! implied by absence; or the privileged broker leased this Instance a real bundle and every
//! later step names that lease. A request that asked for egress on a host with no reachable
//! broker is refused, because serving it from the placeholder would report a working network
//! that drops every packet.
//!
//! The lease outlives nothing. It is released when cleanup releases it, and released again by
//! [`Drop`] on every path that never reached cleanup, because a namespace, TAP, address lease,
//! or port mapping that outlives its Instance is the failure that compounds fastest.

mod intent;
mod lease;

use soma::{BackendFailureKind, DnsPolicy, EgressPolicy, NetworkPolicy};
use soma_guest::{ActivationReceipt, LaunchNetwork};
use soma_kvm::x86_64::NetworkAttachment;
use soma_netd::ClientError;

use crate::TunnelFailure;
use soma_vmm::sandbox::PendingActivation;

pub(super) use self::intent::{BrokerConfiguration, serves};
pub(super) use self::lease::Lease;
#[cfg(test)]
pub(super) use self::lease::tests::{broker, egress_broker};
use super::identity::LaunchIdentity;

/// The network one Instance holds.
pub(super) enum Egress {
    /// The request asked for no egress, so the guest keeps the device it was built with.
    ///
    /// The device drops every frame while its link is down, which is a machine with no network
    /// rather than a machine whose network failed.
    Declined,
    /// The broker leased this Instance one sterile bundle.
    Leased(Box<Lease>),
}

impl Egress {
    /// Obtains the network this request asked for.
    ///
    /// # Errors
    ///
    /// Returns [`BackendFailureKind::Unsupported`] when the request needs egress and this host
    /// has no reachable broker, [`BackendFailureKind::WorkloadRejected`] when the broker
    /// refuses the stated policy, [`BackendFailureKind::CapacityExhausted`] when it has no lease
    /// left, and [`BackendFailureKind::Unavailable`] when it failed at its own work.
    pub(super) fn claim(
        configuration: Option<&BrokerConfiguration>,
        policy: &NetworkPolicy,
        identity: LaunchIdentity,
        (has_device, windowed): (bool, bool),
    ) -> Result<Self, BackendFailureKind> {
        match policy.egress() {
            // A windowed machine starts denied but holds a bundle, so a later window has
            // something to change. Without a broker or a NIC it cannot be served, and it is never
            // served as the bundle-free machine, which could not be opened and so would hide that
            // the request was not honoured.
            EgressPolicy::Denied if windowed => {
                let configuration = configuration.ok_or(BackendFailureKind::Unsupported)?;
                if !has_device {
                    return Err(BackendFailureKind::Unsupported);
                }
                Self::lease(configuration, policy, identity)
            }
            EgressPolicy::Denied => Ok(Self::Declined),
            // A request that stated no preference gets the operator default, which is the
            // public internet, so a sandbox can install packages and reach an API without the
            // caller asking. Nothing was promised, so a host that cannot serve it degrades to
            // the placeholder, and the effective network says so: the guest is reported
            // detached, never connected. Nobody is told of a restart the guest asked for, so the
            // failure is said here.
            EgressPolicy::Unspecified => {
                let (Some(configuration), true) = (configuration, has_device) else {
                    return Ok(Self::Declined);
                };
                let Some(defaulted) = default_policy(policy) else {
                    return Ok(Self::Declined);
                };
                Ok(
                    Self::lease(configuration, &defaulted, identity).unwrap_or_else(|kind| {
                        eprintln!(
                            "soma: a machine that stated no egress starts without a network, the broker gave none: {kind:?}"
                        );
                        Self::Declined
                    }),
                )
            }
            // Saying so is the whole point of a fail-closed network: a host with no broker
            // cannot serve egress that was asked for, and reporting otherwise would describe a
            // machine that reaches nothing.
            _ => {
                let configuration = configuration.ok_or(BackendFailureKind::Unsupported)?;
                Self::lease(configuration, policy, identity)
            }
        }
    }

    fn lease(
        configuration: &BrokerConfiguration,
        policy: &NetworkPolicy,
        identity: LaunchIdentity,
    ) -> Result<Self, BackendFailureKind> {
        let intent = configuration
            .admit(policy)
            .ok_or(BackendFailureKind::WorkloadRejected)?;
        Lease::claim(&configuration.socket, &intent, identity)
            .map(|lease| Self::Leased(Box::new(lease)))
    }

    /// The launch-page network values this Instance is given.
    pub(super) fn launch(
        &self,
        identity: LaunchIdentity,
    ) -> Result<LaunchNetwork, BackendFailureKind> {
        match self {
            Self::Declined => super::boot::link_down_network(identity.guest_cid),
            Self::Leased(lease) => Ok(lease.launch()),
        }
    }

    /// The frame path the machine attaches, when there is one, configured for the contract's
    /// offload capability.
    pub(super) fn attachment(&mut self, enable_offloads: bool) -> Option<NetworkAttachment> {
        match self {
            Self::Declined => None,
            Self::Leased(lease) => lease.attachment(enable_offloads),
        }
    }

    /// What the guest must present before the broker will let traffic flow.
    pub(super) fn pending_activation(&self) -> Option<PendingActivation> {
        match self {
            Self::Declined => None,
            Self::Leased(lease) => Some(lease.pending_activation()),
        }
    }

    /// Dials `port` on the guest from inside its namespace, through the broker.
    pub(super) fn connect_guest(&self, port: u16) -> Result<std::os::fd::OwnedFd, TunnelFailure> {
        match self {
            Self::Declined => Err(TunnelFailure::NoNetwork),
            Self::Leased(lease) => lease.connect_guest(port).map_err(tunnel_failure),
        }
    }

    /// Which thread asks the broker to activate this Instance's network.
    ///
    /// A deferred activation, the default, hands the broker half to the session as a job for
    /// its own thread. `SOMA_ASYNC_ACTIVATION=0` asks from the launching thread instead. Neither
    /// lets a launch return early: the session settles the job before it reports the machine
    /// ready, so a create takes as long as the broker takes to answer either way (ADR 0086).
    pub(super) fn activation(
        &mut self,
        receipt: &ActivationReceipt,
    ) -> Result<soma_vmm::sandbox::Activation, ()> {
        match self {
            Self::Declined => Ok(soma_vmm::sandbox::Activation::Done),
            Self::Leased(lease) if deferred_activation() => Ok(
                soma_vmm::sandbox::Activation::Deferred(lease.activation_job(receipt)),
            ),
            Self::Leased(lease) => lease
                .activate(receipt)
                .map(|()| soma_vmm::sandbox::Activation::Done),
        }
    }

    /// Activates a sealed worker synchronously before allowing it to raise the link.
    pub(super) fn activate_sealed(&mut self, receipt: &ActivationReceipt) -> bool {
        match self {
            Self::Declined => false,
            Self::Leased(lease) => lease.activate(receipt).is_ok(),
        }
    }

    /// Releases whatever this Instance held, and reports whether the broker verified it gone.
    pub(super) fn release(&mut self) -> Released {
        match self {
            Self::Declined => Released::NothingHeld,
            Self::Leased(lease) => lease.release(),
        }
    }
}

/// Whether the session's own thread asks the broker; on unless `SOMA_ASYNC_ACTIVATION` says `0`.
fn deferred_activation() -> bool {
    static MODE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| std::env::var("SOMA_ASYNC_ACTIVATION").map_or(true, |value| value != "0"))
}

/// The policy a request with no stated egress is served: the public internet through the
/// operator's resolvers, keeping whatever else the request did state.
fn default_policy(requested: &NetworkPolicy) -> Option<NetworkPolicy> {
    let dns = match requested.dns() {
        DnsPolicy::Unspecified => DnsPolicy::System,
        other => other.clone(),
    };
    NetworkPolicy::new(
        EgressPolicy::PublicInternet,
        dns,
        requested.published_ports().to_vec(),
    )
    .ok()
}

/// What a release established about the resources the broker held.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Released {
    /// This Instance never held a network resource.
    NothingHeld,
    /// The broker released everything and its live inspection found nothing owned.
    Complete,
    /// The broker was asked but could not confirm; it is asked again while this process lasts.
    Incomplete,
}

/// What a refused or failed dial means to the caller.
///
/// The codes are the broker's own: 18 is an authorization refusal, which for a dial from the
/// Instance's own lease can only be the port allowlist; 6 is a kernel failure at the connect,
/// which is a guest that did not accept; 11 is a bundle the broker no longer holds.
fn tunnel_failure(error: ClientError) -> TunnelFailure {
    match error {
        ClientError::Refused(18) => TunnelFailure::PortNotAllowed,
        ClientError::Refused(6) => TunnelFailure::Unreachable,
        ClientError::Refused(11) => TunnelFailure::NotFound,
        ClientError::Refused(_) | ClientError::Protocol => TunnelFailure::Unavailable,
        ClientError::Unreachable => TunnelFailure::NoNetwork,
    }
}

/// The typed failure one broker refusal becomes.
const fn kind_for(error: ClientError) -> BackendFailureKind {
    match error {
        // No broker is the same condition as no broker configured: an operator fact.
        ClientError::Unreachable => BackendFailureKind::Unsupported,
        // The exchange did not complete, or the broker failed at its own work: a profile that is
        // not the one this host names (2), a missing privilege (5), the kernel (6), a tool (7),
        // the ledger (8, 10), the transfer (13), or a state that has to settle first (16). Another
        // request would have met the same.
        ClientError::Protocol | ClientError::Refused(2 | 5..=8 | 10 | 13 | 16) => {
            BackendFailureKind::Unavailable
        }
        // Every lease of the host is taken, so another host may serve the same request.
        ClientError::Refused(3) => BackendFailureKind::CapacityExhausted,
        // The broker refused what this request asked for.
        ClientError::Refused(_) => BackendFailureKind::WorkloadRejected,
    }
}

#[cfg(test)]
mod tests;
