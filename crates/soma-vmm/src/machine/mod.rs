#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod checkpoint;
mod execute;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod extra_volume;
mod fault;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod file;
mod launch;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod memory;
mod pause;
mod primed;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod pty;
mod stop;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod workspace;

use crate::{
    Generation, InstanceId,
    operation::OperationLedger,
    platform::{Platform, ReadyAuthenticatedGuest, UnavailablePlatform},
};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use crate::platform::KvmPlatform;

pub struct Machine {
    platform: Box<dyn Platform>,
    state: State,
    operations: OperationLedger,
    prepared_generation: Option<Generation>,
    instance_id: Option<InstanceId>,
    guest: Option<ReadyAuthenticatedGuest>,
}

impl Machine {
    #[must_use]
    pub fn new() -> Self {
        Self {
            platform: Box::new(UnavailablePlatform),
            state: State::New,
            operations: OperationLedger::default(),
            prepared_generation: None,
            instance_id: None,
            guest: None,
        }
    }

    /// One Machine backed by the KVM provider, built from the sealed descriptor table.
    ///
    /// Returns `None` when the manifest does not name a whole machine, which is a launcher
    /// fault rather than a request fault: a worker that served the contract with a partial
    /// table would report a Machine that cannot exist.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[must_use]
    pub fn on_jailed_kvm(manifest: &soma_jail::DescriptorManifest) -> Option<Self> {
        Some(Self::with_platform(KvmPlatform::adopt(manifest)?))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
    pub(crate) fn with_platform(platform: impl Platform + 'static) -> Self {
        Self {
            platform: Box::new(platform),
            state: State::New,
            operations: OperationLedger::default(),
            prepared_generation: None,
            instance_id: None,
            guest: None,
        }
    }
}

impl Machine {
    /// Whether the machine was Ready and then ended or stopped being usable, without a stop.
    ///
    /// An operation whose outcome is not certain ends the sandbox session, which releases the
    /// guest, so a worker that holds such a Machine has nothing left to serve. A Launch that failed
    /// never held one and is not lost.
    #[must_use]
    pub const fn is_lost(&self) -> bool {
        matches!(self.state, State::Lost)
    }

    /// Records that a machine that served can serve no more.
    fn lose(&mut self) {
        self.state = State::Lost;
        self.guest = None;
    }
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    New,
    Prepared,
    Launching,
    Ready,
    Paused,
    /// A Launch, a preparation or a stop that failed.
    Failed,
    /// It was Ready, and an operation on it failed ([`Machine::is_lost`]).
    Lost,
    Stopped,
}
