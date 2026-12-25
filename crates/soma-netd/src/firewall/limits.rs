//! What one guest may take of the connection table it shares with the host.
//!
//! Every guest's flows also stand in the host's one connection table, and a full table refuses
//! new connections to every sandbox and to the host itself. The usual maximum of that table is
//! 262,144 entries. A limit on open connections alone does not hold: the kernel leaves a closed
//! TCP connection out of that count, and keeps it in the table for up to two minutes more.

use std::fmt::Write as _;

use super::SandboxRuleset;

/// The open connections one guest may have at once in each direction.
pub const TRACKED_CONNECTIONS: u32 = 16_384;

/// The connections one guest may open each second once its burst is spent.
///
/// With closed ones kept for two minutes, a guest that opens and closes without pause holds about
/// 24,000 entries beside its burst and its open connections.
pub const NEW_CONNECTIONS_PER_SECOND: u32 = 200;

/// The connections one guest may open at once before [`NEW_CONNECTIONS_PER_SECOND`] applies.
pub const NEW_CONNECTION_BURST: u32 = 2_000;

impl SandboxRuleset<'_> {
    /// The forward rules that refuse a new connection past the limits. They stand ahead of every
    /// accept that can open one.
    pub(super) fn render_connection_limits(&self, out: &mut String) {
        if self.intent.egress().forwards() {
            let tap = &self.names.tap;
            limit_open(tap, out);
            // A flow nobody answers stays `new`, so the mark tells its first packet, which is
            // counted, from those after it. The mark lives in this namespace's own table.
            let _ = writeln!(
                out,
                "\t\tiifname \"{tap}\" ct state new ct mark 0 limit rate over {NEW_CONNECTIONS_PER_SECOND}/second burst {NEW_CONNECTION_BURST} packets drop"
            );
            let _ = writeln!(out, "\t\tiifname \"{tap}\" ct state new ct mark set 1");
        }
        if !self.published.is_empty() {
            limit_open(&self.names.sandbox_veth, out);
        }
    }
}

fn limit_open(interface: &str, out: &mut String) {
    let _ = writeln!(
        out,
        "\t\tiifname \"{interface}\" ct state new ct count over {TRACKED_CONNECTIONS} drop"
    );
}
