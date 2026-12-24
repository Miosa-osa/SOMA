//! Which `/30` networks the host already routes, read from its route table.

use std::{collections::BTreeSet, fs, net::Ipv4Addr};

use crate::{Cidr, Error, Step};

/// Every `/30` the host routes, whole or in part, to some link.
///
/// The connected route of an address that is up counts too. An address on a link that is down
/// has none, and takes no traffic from a bundle whose own route names its own link.
pub(crate) fn routed_leases() -> Result<BTreeSet<Cidr>, Error> {
    let text = fs::read_to_string("/proc/thread-self/net/route")
        .map_err(|error| Error::io(Step::ListRoutes, &error))?;
    parse_routes(&text).ok_or(Error::Kernel {
        step: Step::ListRoutes,
        errno: libc::EINVAL,
    })
}

/// Reads the route table's text; none when a line of it is not understood.
fn parse_routes(text: &str) -> Option<BTreeSet<Cidr>> {
    // The kernel prints each address as the native integer its network-order bytes make.
    let address = |field: &str| {
        let bytes = u32::from_str_radix(field, 16).ok()?.to_ne_bytes();
        Some(Ipv4Addr::from(bytes))
    };
    let mut leases = BTreeSet::new();
    for line in text.lines().skip(1).filter(|line| !line.trim().is_empty()) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (destination, mask) = (address(fields.get(1)?)?, address(fields.get(7)?)?);
        if mask.to_bits().leading_ones() >= 30 {
            leases.insert(Cidr::v4(destination, 30).ok()?);
        }
    }
    Some(leases)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_endian = "little")]
    #[test]
    fn a_route_no_wider_than_a_lease_takes_the_lease_it_is_in() {
        let table = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
            up\t00000000\t010071CB\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
            up\t0000C90A\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n\
            old\t0400C80A\t0600C90A\t0003\t0\t0\t0\tFCFFFFFF\t0\t0\t0\n\
            old\t0A00C90A\t00000000\t0005\t0\t0\t0\tFFFFFFFF\t0\t0\t0\n";
        let lease = |third, last| Cidr::V4(Ipv4Addr::new(10, third, 0, last), 30);
        assert_eq!(
            parse_routes(table),
            Some(BTreeSet::from([lease(200, 4), lease(201, 8)]))
        );
        assert_eq!(parse_routes("header\nold\tnot-hex\n"), None);
        assert!(routed_leases().is_ok());
    }
}
