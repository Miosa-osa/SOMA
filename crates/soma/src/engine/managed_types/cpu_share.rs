//! The share of the host's CPU a launch asks for beside its allocation (ADR 0092).

use super::LaunchMachineRequest;

impl LaunchMachineRequest {
    /// Gives the machine half the fair CPU share of its allocation under contention
    /// (`cpu_tier == "eco"`). Bursting follows the host's policy as for a shared launch.
    #[must_use]
    pub const fn with_eco_cpu(mut self, eco: bool) -> Self {
        self.eco_cpu = eco;
        self
    }

    /// Whether the launch requested the reduced fair CPU share.
    #[must_use]
    pub const fn eco_cpu(&self) -> bool {
        self.eco_cpu
    }
}
