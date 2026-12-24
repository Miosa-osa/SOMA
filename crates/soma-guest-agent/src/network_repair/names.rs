//! The resolver and hosts files a network repair leaves in `/etc`.

use std::io;
use std::path::Path;

use soma_guest::LaunchNetwork;

use crate::contained_read;

use super::{NetworkError, NetworkStep};

/// The longest hosts file whose other lines are kept, as at boot.
const MAX_HOSTS_BYTES: u64 = 4 * 1024 * 1024;

/// Writes the two files of `next` in `directory`.
pub(super) fn write_identity(
    directory: &Path,
    previous: Option<(&LaunchNetwork, &str)>,
    next: (&LaunchNetwork, &str),
) -> Result<(), NetworkError> {
    let hosts = previous.map_or_else(
        || hosts_file(next.1, next.0.address()).into_bytes(),
        |previous| renamed_hosts(directory, previous, next),
    );
    write(directory, &resolver_file(next.0.resolver()), &hosts)
}

/// The hosts file in `directory` with only the line of `previous` replaced.
pub(super) fn renamed_hosts(
    directory: &Path,
    previous: (&LaunchNetwork, &str),
    next: (&LaunchNetwork, &str),
) -> Vec<u8> {
    let entry = |(network, hostname): (&LaunchNetwork, _)| Named {
        hostname,
        address: network.address(),
    };
    renamed(directory, entry(previous), entry(next))
}

/// Writes `resolv.conf` and `hosts` in `directory`, where a workload may have put anything.
pub(super) fn write(directory: &Path, resolver: &str, hosts: &[u8]) -> Result<(), NetworkError> {
    contained_read::replace(&directory.join("resolv.conf"), resolver.as_bytes(), 0o644)
        .map_err(|error| failure(&error))?;
    write_hosts(directory, hosts)
}

/// Writes `hosts` alone, on the same terms.
pub(super) fn write_hosts(directory: &Path, hosts: &[u8]) -> Result<(), NetworkError> {
    contained_read::replace(&directory.join("hosts"), hosts, 0o644).map_err(|error| failure(&error))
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

/// One name and the address it stands for in the hosts file.
#[derive(Clone, Copy)]
pub(super) struct Named<'a> {
    pub(super) hostname: &'a str,
    pub(super) address: [u8; 4],
}

/// The hosts file in `directory` with the line of `previous` replaced by that of `next`.
///
/// Every other line is the image's or the workload's and stays as it is, byte for byte. A file
/// that cannot be kept (a link, no regular file, or over [`MAX_HOSTS_BYTES`]) has none to keep, and
/// becomes the two lines a first boot writes.
pub(super) fn renamed(directory: &Path, previous: Named<'_>, next: Named<'_>) -> Vec<u8> {
    contained_read::regular_unlinked(&directory.join("hosts"), MAX_HOSTS_BYTES).map_or_else(
        |_| hosts_file(next.hostname, next.address).into_bytes(),
        |hosts| rename(&hosts, previous, next),
    )
}

/// Only a line of exactly the previous address and name is the agent's own. One the workload
/// added a name to is the workload's.
fn rename(hosts: &[u8], previous: Named<'_>, next: Named<'_>) -> Vec<u8> {
    let address = dotted(previous.address);
    let own = [address.as_bytes(), previous.hostname.as_bytes()];
    let line = format!("{} {}\n", dotted(next.address), next.hostname);
    let mut kept = Vec::with_capacity(hosts.len().saturating_add(line.len()));
    let (mut localhost, mut named) = (false, false);
    for text in hosts.split_inclusive(|byte| *byte == b'\n') {
        let words = || {
            text.split(u8::is_ascii_whitespace)
                .filter(|word| !word.is_empty())
        };
        if words().eq(own) {
            if !named {
                kept.extend_from_slice(line.as_bytes());
            }
            named = true;
            continue;
        }
        localhost |= words()
            .take_while(|word| !word.starts_with(b"#"))
            .skip(1)
            .any(|word| word == b"localhost");
        kept.extend_from_slice(text);
    }
    if !named {
        if kept.last().is_some_and(|byte| *byte != b'\n') {
            kept.push(b'\n');
        }
        kept.extend_from_slice(line.as_bytes());
    }
    if !localhost {
        kept.splice(0..0, *b"127.0.0.1 localhost\n");
    }
    kept
}

fn dotted(address: [u8; 4]) -> String {
    format!(
        "{}.{}.{}.{}",
        address[0], address[1], address[2], address[3]
    )
}
