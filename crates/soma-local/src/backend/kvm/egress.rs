//! Opening and closing the egress of the windowed machine this process holds.

use soma::{InstanceId, NetworkPolicy};

use super::{KvmBackend, evidence::effective_network, network::Egress};
use crate::{EgressSetFailure, EgressSetOutcome, EgressSetRequest};

impl KvmBackend {
    /// Applies `request` to the sandbox this process is driving.
    ///
    /// Only a sandbox launched windowed holds a bundle meant to be changed, so a machine that
    /// merely has public egress, or none, is refused rather than altered. The network the machine
    /// reports about itself follows the change, so an inspection never describes a window that is
    /// closed as open, or the reverse.
    ///
    /// A close needs only the broker, so it is made for a machine that no longer answers too: its
    /// guest may still use the network, and an open is refused.
    pub(super) fn set_egress_resident(
        &mut self,
        instance: &InstanceId,
        request: EgressSetRequest,
    ) -> Result<EgressSetOutcome, EgressSetFailure> {
        let held = self.live.as_mut().filter(|live| &live.instance == instance);
        let live = held.ok_or(EgressSetFailure::NotFound)?;
        if request.open && !live.held.is_usable() {
            return Err(EgressSetFailure::Unavailable);
        }
        if !live.windowed {
            return Err(EgressSetFailure::NotWindowed);
        }
        let Egress::Leased(lease) = &mut live.egress else {
            return Err(EgressSetFailure::NotWindowed);
        };
        let outcome = lease.set_egress(request)?;
        live.network = effective_network(&live.egress, &policy(outcome));
        Ok(outcome)
    }

    /// What denies the egress of the windowed machine this process holds, for a thread that does
    /// not hold the machine. `None` for exactly the machines [`Self::set_egress_resident`]
    /// refuses to change, so a machine whose egress can be opened always has one.
    pub(super) fn egress_denier(&mut self, instance: &InstanceId) -> Option<Deny> {
        let live = self.live_for(instance).filter(|live| live.windowed)?;
        match &live.egress {
            Egress::Leased(lease) => Some(lease.denier()),
            Egress::Declined => None,
        }
    }

    /// Makes the network this machine reports follow a deny that did not pass through
    /// [`Self::set_egress_resident`]: the host's own, at the end of a window.
    pub(super) fn egress_was_denied(&mut self, instance: &InstanceId) {
        if let Some(live) = self.live_for(instance).filter(|live| live.windowed) {
            live.network = effective_network(&live.egress, &policy(DENIED));
        }
    }
}

/// Asks the broker to deny one machine's egress, and answers what is then in force.
pub(super) type Deny = Box<dyn FnMut() -> Result<EgressSetOutcome, EgressSetFailure> + Send>;

/// What a deny that landed leaves in force.
const DENIED: EgressSetOutcome = EgressSetOutcome {
    open: false,
    dns: false,
    changed: true,
};

/// The policy the broker now enforces, in the portable vocabulary.
fn policy(outcome: EgressSetOutcome) -> NetworkPolicy {
    use soma::{DnsPolicy, EgressPolicy};
    let (egress, dns) = match (outcome.open, outcome.dns) {
        (false, _) => (EgressPolicy::Denied, DnsPolicy::Denied),
        (true, true) => (EgressPolicy::PublicInternet, DnsPolicy::System),
        (true, false) => (EgressPolicy::PublicInternet, DnsPolicy::Denied),
    };
    NetworkPolicy::new(egress, dns, Vec::new()).unwrap_or_else(|_| NetworkPolicy::isolated())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reported_policy_follows_the_window() {
        use soma::{DnsPolicy, EgressPolicy};
        let closed = policy(EgressSetOutcome {
            open: false,
            dns: false,
            changed: true,
        });
        assert_eq!(closed.egress(), EgressPolicy::Denied);
        assert_eq!(closed.dns(), &DnsPolicy::Denied);

        let open = policy(EgressSetOutcome {
            open: true,
            dns: true,
            changed: true,
        });
        assert_eq!(open.egress(), EgressPolicy::PublicInternet);
        assert_eq!(open.dns(), &DnsPolicy::System);

        // Open without DNS must report no DNS, never the default resolver.
        let open_without_dns = policy(EgressSetOutcome {
            open: true,
            dns: false,
            changed: false,
        });
        assert_eq!(open_without_dns.dns(), &DnsPolicy::Denied);
    }
}
