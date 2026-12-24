//! The resolver and hosts files a network repair leaves in `/etc`.

use std::io;
use std::path::Path;

use crate::contained_read;

use super::{NetworkError, NetworkStep};

/// Writes `resolv.conf` and `hosts` in `directory`, where a workload may have put anything.
pub(super) fn write(directory: &Path, resolver: &str, hosts: &str) -> Result<(), NetworkError> {
    contained_read::replace(&directory.join("resolv.conf"), resolver.as_bytes(), 0o644)
        .map_err(|error| failure(&error))?;
    write_hosts(directory, hosts)
}

/// Writes `hosts` alone, on the same terms.
pub(super) fn write_hosts(directory: &Path, hosts: &str) -> Result<(), NetworkError> {
    contained_read::replace(&directory.join("hosts"), hosts.as_bytes(), 0o644)
        .map_err(|error| failure(&error))
}

fn failure(error: &io::Error) -> NetworkError {
    NetworkError {
        step: NetworkStep::Resolver,
        errno: error.raw_os_error().unwrap_or(0),
    }
}

/// Renders the resolver configuration for the single launch resolver.
#[must_use]
pub(super) fn resolver_file(resolver: [u8; 4]) -> String {
    format!(
        "nameserver {}\noptions timeout:2 attempts:2\n",
        dotted(resolver)
    )
}

/// Renders the hosts file binding the fresh hostname to the fresh address.
#[must_use]
pub(super) fn hosts_file(hostname: &str, address: [u8; 4]) -> String {
    format!("127.0.0.1 localhost\n{} {hostname}\n", dotted(address))
}

fn dotted(address: [u8; 4]) -> String {
    format!(
        "{}.{}.{}.{}",
        address[0], address[1], address[2], address[3]
    )
}
