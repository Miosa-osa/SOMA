//! TAP creation inside the sandbox namespace.
//!
//! The device is opened through `/dev/net/tun` with `IFF_TAP | IFF_NO_PI | IFF_VNET_HDR`,
//! configured with the 12-byte `virtio_net_hdr_v1` header size and TCP checksum/TSO offloads,
//! is never made persistent, receives the broker-side MAC, MTU, and gateway address, and stays
//! down. The returned descriptor is the only handle the VMM will ever receive.

#![allow(unsafe_code)]

use std::{
    fs::OpenOptions,
    net::Ipv4Addr,
    os::fd::{AsRawFd, OwnedFd},
};

use crate::{
    Error, Step,
    link::{self, ifreq},
};

const TUN_DEVICE: &str = "/dev/net/tun";
const MTU: u32 = 1500;
/// Size of `struct virtio_net_hdr_v1`, matching `VirtIO` 1.2 section 5.1.6.
const VIRTIO_NET_HDR_SIZE: libc::c_int = 12;
/// Linux `TUNGETIFF` (`_IOR('T', 210, unsigned int)`).
const TUNGETIFF: libc::Ioctl = 0x8004_54D2;
/// Linux `TUNSETVNETHDRSZ` (`_IOW('T', 216, int)`).
const TUNSETVNETHDRSZ: libc::Ioctl = 0x4004_54D8;
/// Linux `TUNSETOFFLOAD` (`_IOW('T', 208, unsigned int)`).
const TUNSETOFFLOAD: libc::Ioctl = 0x4004_54D0;
/// Linux `TUN_F_CSUM`: host accepts/delivers packets with partial checksum.
const TUN_F_CSUM: libc::c_ulong = 0x01;
/// Linux `TUN_F_TSO4`: host accepts/delivers IPv4 TCP segmentation offload.
const TUN_F_TSO4: libc::c_ulong = 0x02;
/// Linux `TUN_F_TSO6`: host accepts/delivers IPv6 TCP segmentation offload.
const TUN_F_TSO6: libc::c_ulong = 0x04;
/// Default TAP offload mask matching the virtio-net offload feature set.
const TAP_OFFLOADS: libc::c_ulong = TUN_F_CSUM | TUN_F_TSO4 | TUN_F_TSO6;

/// Everything the TAP needs at creation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TapSpec<'a> {
    pub(crate) name: &'a str,
    pub(crate) mac: [u8; 6],
    pub(crate) gateway: Ipv4Addr,
    pub(crate) prefix: u8,
}

/// Creates the TAP in the calling thread's namespace and returns its descriptor.
pub(crate) fn create(spec: TapSpec<'_>) -> Result<OwnedFd, Error> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(TUN_DEVICE)
        .map_err(|error| {
            if error.raw_os_error() == Some(libc::ENOENT) {
                Error::MissingPrivilege("/dev/net/tun")
            } else {
                Error::io(Step::OpenTun, &error)
            }
        })?;
    let fd: OwnedFd = file.into();
    let flags = i16::try_from(libc::IFF_TAP | libc::IFF_NO_PI | libc::IFF_VNET_HDR)
        .map_err(|_| Error::InvalidState("tap flags"))?;
    let mut data = [0; 24];
    data[..2].copy_from_slice(&flags.to_ne_bytes());
    let mut req = ifreq(spec.name, data);
    // SAFETY: `TUNSETIFF` reads one `struct ifreq` and writes it back with the name it gave the
    // device; `req` is a valid, exclusively borrowed 40-byte local of that layout and the
    // descriptor is an open `/dev/net/tun` handle.
    let result = unsafe { libc::ioctl(fd.as_raw_fd(), libc::TUNSETIFF, &raw mut req) };
    if result != 0 {
        return Err(Error::kernel(Step::TunSetIff));
    }
    let hdr_size = VIRTIO_NET_HDR_SIZE;
    // SAFETY: `TUNSETVNETHDRSZ` reads one `c_int` header size via pointer from a live local,
    // and `fd` is a bound `/dev/net/tun` handle opened with `IFF_VNET_HDR`.
    let hdr_result = unsafe { libc::ioctl(fd.as_raw_fd(), TUNSETVNETHDRSZ, &raw const hdr_size) };
    if hdr_result != 0 {
        return Err(Error::kernel(Step::TunSetVnetHdrSz));
    }
    // SAFETY: `TUNSETOFFLOAD` takes the `TUN_F_*` bitmask directly by value (not a pointer)
    // per Linux `drivers/net/tun.c`, and `fd` is a bound `/dev/net/tun` handle.
    let offload_result = unsafe { libc::ioctl(fd.as_raw_fd(), TUNSETOFFLOAD, TAP_OFFLOADS) };
    if offload_result != 0 {
        return Err(Error::kernel(Step::TunSetOffload));
    }
    let socket = link::control_socket()?;
    link::set_hwaddr(&socket, spec.name, spec.mac)?;
    link::set_mtu(&socket, spec.name, MTU)?;
    link::set_address(&socket, spec.name, spec.gateway, spec.prefix)?;
    if link::is_up(&socket, spec.name)? {
        return Err(Error::InvalidState("tap came up during creation"));
    }
    Ok(fd)
}

/// Probes whether `tap` was opened with `IFF_VNET_HDR` and configures its kernel offload mask
/// to match the guest machine contract.
///
/// Returns `true` when the TAP descriptor carries a 12-byte `virtio_net_hdr_v1` prefix on every
/// read and write, or `false` when it is a plain Ethernet-frame TAP (for example from an older
/// `soma-netd` daemon or a non-TAP test descriptor). When `IFF_VNET_HDR` is active and
/// `enable_offloads` is `false` (contracts V1 through V6), `TUNSETOFFLOAD(0)` clears kernel GSO
/// and checksum offloads so Linux delivers fully checksummed non-GSO frames with zeroed headers.
#[must_use]
pub fn configure_tap_offloads(tap: &std::fs::File, enable_offloads: bool) -> bool {
    let mut req = ifreq("", [0; 24]);
    // SAFETY: `TUNGETIFF` writes one `struct ifreq` into `req`; `req` is a valid 40-byte local
    // of that layout and `tap` is an open descriptor owned by the caller.
    if unsafe { libc::ioctl(tap.as_raw_fd(), TUNGETIFF, &raw mut req) } != 0 {
        return false;
    }
    let flags = i16::from_ne_bytes([req.data[0], req.data[1]]);
    if i32::from(flags) & libc::IFF_VNET_HDR == 0 {
        return false;
    }
    let mask = if enable_offloads { TAP_OFFLOADS } else { 0 };
    // SAFETY: `TUNSETOFFLOAD` takes the `TUN_F_*` bitmask directly by value (not a pointer)
    // per Linux `drivers/net/tun.c`, and `TUNGETIFF` just verified `tap` is a bound TUN/TAP fd.
    let _ignored = unsafe { libc::ioctl(tap.as_raw_fd(), TUNSETOFFLOAD, mask) };
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_vnet_header_and_offload_constants_match_linux_abi() {
        let flags = i16::try_from(libc::IFF_TAP | libc::IFF_NO_PI | libc::IFF_VNET_HDR)
            .expect("tap flags fit in i16");
        assert_eq!(flags, 0x5002);
        assert_eq!(VIRTIO_NET_HDR_SIZE, 12);
        assert_eq!(TUNGETIFF, 0x8004_54D2);
        assert_eq!(TUNSETVNETHDRSZ, 0x4004_54D8);
        assert_eq!(TUNSETOFFLOAD, 0x4004_54D0);
        assert_eq!(TAP_OFFLOADS, 0x07);
    }

    #[test]
    fn configure_tap_offloads_returns_false_for_non_tap_descriptors() {
        let regular = std::fs::File::open("/dev/null").expect("open /dev/null");
        assert!(!configure_tap_offloads(&regular, true));
        assert!(!configure_tap_offloads(&regular, false));
    }

    #[test]
    fn tap_creation_without_privilege_fails_typed() {
        if crate::namespace::NetNamespace::probe_privilege().is_ok() {
            return;
        }
        let error = create(TapSpec {
            name: "tap0",
            mac: [2, 0, 0, 0, 0, 1],
            gateway: Ipv4Addr::new(10, 200, 0, 1),
            prefix: 30,
        })
        .expect_err("unprivileged");
        assert!(matches!(
            error,
            Error::MissingPrivilege(_)
                | Error::Kernel {
                    step: Step::OpenTun | Step::TunSetIff,
                    ..
                }
        ));
    }
}
