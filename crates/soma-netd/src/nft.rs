//! Version 1 nftables and conntrack mechanism: pinned binaries fed structured text.
//!
//! The broker never composes shell; it executes `/usr/sbin/nft -f -` with the generated
//! ruleset on standard input inside the calling thread's namespace, and
//! `/usr/sbin/conntrack -D`, selecting the entries by zone in the host namespace and by the guest's
//! address in the sandbox namespace.
//!
//! The read-only questions do not go through a tool at all. Presence and listing are asked
//! over `nf_tables` netlink by [`netlink`], because a read carries no transaction and so pays
//! neither a process spawn nor an `nf_tables` commit; the two probes on the activation path and
//! the two on the release path each cost about five milliseconds as tool invocations and
//! about a tenth of one as netlink reads.
//!
//! Applying a ruleset stays on the tool deliberately. The measured cost of an application is
//! the kernel's own commit, not the tool around it: on the eval host any state changing
//! `nf_tables` transaction costs about fourteen milliseconds whoever submits it, against about
//! one and a half milliseconds of tool startup and parsing, so encoding every rule expression
//! over netlink would remove a tenth of one application in exchange for a large mechanism.
//!
//! Presence of one table is asked of that table alone; only reconciliation, which must find
//! tables no ledger record names, lists the whole namespace.
//!
//! Every invocation is contained by [`soma_supervise`], which the Generation compiler already
//! uses for its build tools: the tool leads its own process group, an absolute deadline bounds
//! the wait, the retained output is bounded before it is allocated, and a timeout, a failed
//! ruleset write, a capture overflow, or a descendant holding the pipes terminates the whole
//! group and reports a typed [`Error::Tool`].
//! The single-threaded broker therefore always regains control, so release and reconciliation
//! stay available even when a tool wedges.

use std::{net::Ipv4Addr, process::Command, time::Duration};

use soma_supervise::{Contained, Output, Uncontained};

use crate::{ConntrackZone, Error, Tool};

mod netlink;

const NFT: &str = "/usr/sbin/nft";
const CONNTRACK: &str = "/usr/sbin/conntrack";

/// Absolute deadline for one privileged tool invocation.
///
/// A ruleset transaction or a conntrack zone flush is a bounded kernel operation; anything
/// slower is a wedged tool rather than a slow one, and cleanup must not wait for it.
pub(crate) const DEADLINE: Duration = Duration::from_secs(10);

/// One bounded invocation of one privileged tool.
struct Invocation<'a> {
    tool: Tool,
    program: &'a str,
    arguments: &'a [&'a str],
    deadline: Duration,
}

impl Invocation<'_> {
    /// Runs the tool with `input` on standard input and returns its bounded output.
    ///
    /// A write that the tool refuses is the operation's failure, not a discarded detail.
    fn run(&self, input: &str) -> Result<Output, Error> {
        self.contained(input, |contained| contained)
    }

    /// Runs the tool without input and throws its standard output away, however much it is.
    fn run_silent(&self) -> Result<Output, Error> {
        self.contained("", Contained::discard_stdout)
    }

    fn contained(
        &self,
        input: &str,
        configure: impl FnOnce(Contained) -> Contained,
    ) -> Result<Output, Error> {
        let mut command = Command::new(self.program);
        command.args(self.arguments);
        let refused = Error::Tool {
            tool: self.tool,
            status: None,
        };
        configure(Contained::new(command, self.deadline))
            .run(|stdin| stdin.write_all(input.as_bytes()).map_err(|_| refused))
            .map_err(|failure| match failure {
                Uncontained::Input(error) => error,
                Uncontained::Spawn | Uncontained::Terminated | Uncontained::Lost => Error::Tool {
                    tool: self.tool,
                    status: None,
                },
            })
    }
}

fn nft<'a>(arguments: &'a [&'a str]) -> Invocation<'a> {
    Invocation {
        tool: Tool::Nft,
        program: NFT,
        arguments,
        deadline: DEADLINE,
    }
}

/// Applies one complete ruleset text.
pub(crate) fn apply(ruleset: &str) -> Result<(), Error> {
    let output = nft(&["-f", "-"]).run(ruleset)?;
    if output.succeeded() {
        Ok(())
    } else {
        Err(Error::Tool {
            tool: Tool::Nft,
            status: output.exit_code,
        })
    }
}

/// Lists the `inet` table names of the calling thread's namespace.
pub(crate) fn list_tables() -> Result<Vec<String>, Error> {
    netlink::list_tables()
}

/// Reports whether one `inet` table exists in the calling thread's namespace.
///
/// The question is asked of that one table rather than of the whole namespace, so the answer
/// stays bounded no matter how many tables the namespace holds and cleanup can never be
/// disabled by an accumulation of leaked tables.
pub(crate) fn table_exists(name: &str) -> Result<bool, Error> {
    netlink::table_exists(name)
}

/// Deletes one `inet` table; returns `false` when it was already absent.
pub(crate) fn delete_table(name: &str) -> Result<bool, Error> {
    if !table_exists(name)? {
        return Ok(false);
    }
    apply(&format!("delete table inet {name}\n")).map(|()| true)
}

/// Flushes entries whose original direction uses the bundle's zone.
pub(crate) fn flush_zone(zone: ConntrackZone) -> Result<(), Error> {
    flush_matching("--orig-zone", &zone.get().to_string())
}

/// Flushes the entries of the calling thread's namespace that `guest` opened.
///
/// Used inside a bundle's sandbox namespace when its egress is closed. The namespace also tracks
/// connections that came in, to a published port or from the broker. Those stay: their entries
/// admit only the guest's replies, and without them, with loose tracking off, they would hang.
pub(crate) fn flush_opened_by(guest: Ipv4Addr) -> Result<(), Error> {
    flush_matching("--orig-src", &guest.to_string())
}

/// Deletes the entries one option selects; none is success.
///
/// The tool prints every entry it deletes and a guest decides how many there are, so its standard
/// output is not kept.
fn flush_matching(option: &str, value: &str) -> Result<(), Error> {
    let output = Invocation {
        tool: Tool::Conntrack,
        program: CONNTRACK,
        arguments: &["-D", option, value],
        deadline: DEADLINE,
    }
    .run_silent()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.succeeded() || stderr.contains("0 flow entries have been deleted") {
        Ok(())
    } else {
        Err(Error::Tool {
            tool: Tool::Conntrack,
            status: output.exit_code,
        })
    }
}

/// Reads the rules of one chain of one `inet` table in the calling thread's namespace.
pub(crate) fn chain_text(table: &str, chain: &str) -> Result<String, Error> {
    let output = nft(&["list", "chain", "inet", table, chain]).run("")?;
    if output.succeeded() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(Error::Tool {
            tool: Tool::Nft,
            status: output.exit_code,
        })
    }
}

/// Whether the text of a sandbox `forward` chain lets the guest open connections outward.
///
/// The guest's way out is an accept rule that matches traffic arriving on its TAP and names the
/// `new` connection state. Replies and the broker's own inbound rules arrive on the veth or name
/// only `established`, so they do not count. The state list is read as a set of words because the
/// tool prints it in its own order.
pub(crate) fn chain_forwards(text: &str, tap: &str) -> bool {
    let tap = format!("iifname \"{tap}\"");
    text.lines().any(|line| {
        let line = line.trim();
        line.contains(&tap)
            && line.ends_with("accept")
            && line.split_once("ct state").is_some_and(|(_, states)| {
                states
                    .trim_end_matches("accept")
                    .split([',', ' '])
                    .any(|state| state == "new")
            })
    })
}

#[cfg(test)]
mod tests;
