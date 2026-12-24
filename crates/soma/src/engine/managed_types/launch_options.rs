//! Launch options that change what a host may do on its own (ADR 0090).

use super::LaunchMachineRequest;

impl LaunchMachineRequest {
    /// Asks the host not to end this machine because nobody addressed it for a while.
    ///
    /// A host otherwise ends a machine its clients abandoned. A caller that sets this owns the
    /// machine until it stops or destroys it, so it must keep the identity it launched.
    #[must_use]
    pub const fn with_keep_alive(mut self, keep_alive: bool) -> Self {
        self.keep_alive = keep_alive;
        self
    }

    /// Whether the launch asked the host not to end the machine for idleness.
    #[must_use]
    pub const fn keep_alive(&self) -> bool {
        self.keep_alive
    }

    /// Refuses the launch, before a machine is built, unless a prepared machine serves it.
    ///
    /// A backend with no prepared machine for the shape answers
    /// [`crate::BackendFailureKind::PreparedPoolShort`] instead of restoring one on demand, so a
    /// caller that would reject an on-demand machine never has one built for it.
    #[must_use]
    pub const fn with_require_prepared(mut self, require_prepared: bool) -> Self {
        self.require_prepared = require_prepared;
        self
    }

    /// Whether the launch must be served by a prepared machine.
    #[must_use]
    pub const fn require_prepared(&self) -> bool {
        self.require_prepared
    }
}
