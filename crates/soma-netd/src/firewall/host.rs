//! nftables ruleset generation for the host-namespace side of one bundle.
//!
//! The host table binds the bundle's conntrack zone to its veth, masquerades the guest lease
//! toward the uplink, drops the protected set a second time, refuses spoofed sources, and
//! admits no unsolicited traffic toward the guest until the ingress slice exists.

use std::fmt::Write as _;

use super::{BundleNames, protected_sets};
use crate::{ConntrackZone, InterfaceName, ProtectedSet, ipam::Lease};

/// Everything the host ruleset depends on.
#[derive(Clone, Debug)]
pub struct HostRuleset<'a> {
    /// Kernel names.
    pub names: &'a BundleNames,
    /// The guest lease.
    pub lease: Lease,
    /// The host uplink interface.
    pub uplink: &'a InterfaceName,
    /// The bundle's conntrack zone.
    pub zone: ConntrackZone,
    /// The complete protected set.
    pub protected: &'a ProtectedSet,
}

impl HostRuleset<'_> {
    /// Renders the complete `nft -f` text, starting with a flush of the same table.
    #[must_use]
    pub fn render(&self) -> String {
        let table = &self.names.host_table;
        let veth = &self.names.host_veth;
        let uplink = self.uplink.as_str();
        let guest = self.lease.guest();
        let zone = self.zone.get();
        let mut out = String::new();
        let _ = writeln!(out, "table inet {table}");
        let _ = writeln!(out, "delete table inet {table}");
        let _ = writeln!(out, "table inet {table} {{");
        protected_sets(self.protected, &mut out);
        let _ = writeln!(out, "\tchain zone {{");
        let _ = writeln!(
            out,
            "\t\ttype filter hook prerouting priority raw; policy accept;"
        );
        let _ = writeln!(out, "\t\tiifname \"{veth}\" ct original zone set {zone}");
        let _ = writeln!(out, "\t}}");
        let _ = writeln!(out, "\tchain forward {{");
        let _ = writeln!(
            out,
            "\t\ttype filter hook forward priority filter; policy accept;"
        );
        let _ = writeln!(out, "\t\tiifname \"{veth}\" ip saddr != {guest} drop");
        let _ = writeln!(out, "\t\tiifname \"{veth}\" meta nfproto ipv6 drop");
        // The guest's answer on a published port is addressed to the client here, because the
        // source translation has been undone by now, and a client on a private network lies in
        // the protected set. This accepts only the reply half of a connection that somebody else
        // opened and this host translated toward the guest, wherever that client is reached, so
        // the drops below still meet every packet of a connection the guest opens. It is an
        // accept rather than a condition on the drop, because a packet conntrack does not track
        // has no direction and would slip past such a drop. IPv6 has no publication and is
        // refused above.
        let _ = writeln!(
            out,
            "\t\tiifname \"{veth}\" ip saddr {guest} ct direction reply ct state established ct status dnat accept"
        );
        let _ = writeln!(out, "\t\tiifname \"{veth}\" ip daddr @protected4 drop");
        let _ = writeln!(out, "\t\tiifname \"{veth}\" ip6 daddr @protected6 drop");
        let _ = writeln!(out, "\t\tiifname \"{veth}\" oifname != \"{uplink}\" drop");
        let _ = writeln!(
            out,
            "\t\toifname \"{veth}\" ip daddr {guest} ct status dnat accept"
        );
        let _ = writeln!(
            out,
            "\t\toifname \"{veth}\" ct state new,invalid,untracked drop"
        );
        let _ = writeln!(out, "\t}}");
        let _ = writeln!(out, "\tchain input {{");
        let _ = writeln!(
            out,
            "\t\ttype filter hook input priority filter; policy accept;"
        );
        let _ = writeln!(
            out,
            "\t\tiifname \"{veth}\" ct status dnat ct state established,related accept"
        );
        let _ = writeln!(out, "\t\tiifname \"{veth}\" drop");
        let _ = writeln!(out, "\t}}");
        let _ = writeln!(out, "\tchain nat {{");
        let _ = writeln!(
            out,
            "\t\ttype nat hook postrouting priority srcnat; policy accept;"
        );
        let _ = writeln!(out, "\t\toifname \"{uplink}\" ip saddr {guest} masquerade");
        let _ = writeln!(out, "\t}}");
        let _ = writeln!(out, "}}");
        out
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::SubnetPlan;

    /// The guest's answer to a published client passes ahead of the drops a private client, or
    /// one beside the uplink, would meet, and behind those that fix its source and refuse IPv6.
    /// Nothing else that comes from the guest is accepted.
    #[test]
    fn the_answer_to_a_published_client_is_all_the_forward_chain_accepts_from_the_guest() {
        let names = BundleNames::new("0a0b0c0d");
        let ruleset = HostRuleset {
            names: &names,
            lease: SubnetPlan::new(Ipv4Addr::new(10, 200, 0, 0), 16)
                .expect("plan")
                .lease(5)
                .expect("lease"),
            uplink: &InterfaceName::new("uplink0").expect("name"),
            zone: ConntrackZone::new(6).expect("zone"),
            protected: &ProtectedSet::certified_default(),
        }
        .render();
        let start = ruleset.find("chain forward {").expect("forward chain");
        let from_guest: Vec<&str> = ruleset[start..]
            .lines()
            .take_while(|line| *line != "\t}")
            .filter_map(|line| line.trim().strip_prefix("iifname \"sv0a0b0c0d\" "))
            .collect();
        assert_eq!(
            from_guest,
            [
                "ip saddr != 10.200.0.22 drop",
                "meta nfproto ipv6 drop",
                "ip saddr 10.200.0.22 ct direction reply ct state established ct status dnat accept",
                "ip daddr @protected4 drop",
                "ip6 daddr @protected6 drop",
                "oifname != \"uplink0\" drop",
            ]
        );
    }
}
