//! Who owns a sandbox after an import was refused, or accepted, over one that is already here.
//!
//! The commit itself needs an encrypted checkpoint root, so the import is a closure here.

use soma::{InstanceId, ManagedFailure};
use soma_local::CheckpointFailure;

use super::owned_by;
use crate::{
    facade::{
        CommandOutcome, FileOutcome, LifecycleOutcome, SandboxFacade, SandboxSnapshot,
        SandboxStorage, TerminalOutcome,
    },
    owners::{Access, Owners, Resource},
    tenant::identify,
};

const TENANT: &str = "wl-import";

/// A service that holds one sandbox, or none.
struct Host {
    here: bool,
    owners: Owners,
}

impl SandboxStorage for Host {
    fn owners(&self) -> Option<&Owners> {
        Some(&self.owners)
    }
}

impl SandboxFacade for Host {
    fn hosts_addressable_sandboxes(&self) -> bool {
        true
    }
    fn holds(&mut self, _: &InstanceId) -> Result<bool, ManagedFailure> {
        Ok(self.here)
    }
    fn launch(
        &mut self,
        _: soma::LaunchMachineRequest,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        unreachable!("an import launches nothing")
    }
    fn inspect(
        &mut self,
        _: soma::InspectMachineRequest,
    ) -> Result<SandboxSnapshot, ManagedFailure> {
        unreachable!("an import inspects nothing")
    }
    fn execute(
        &mut self,
        _: soma::ExecuteMachineRequest,
    ) -> Result<CommandOutcome, ManagedFailure> {
        unreachable!("an import runs nothing")
    }
    fn file(&mut self, _: soma::FileMachineRequest) -> Result<FileOutcome, ManagedFailure> {
        unreachable!("an import touches no guest")
    }
    fn terminal(&mut self, _: soma::PtyMachineRequest) -> Result<TerminalOutcome, ManagedFailure> {
        unreachable!("an import touches no guest")
    }
    fn list(&mut self) -> Result<soma::MachineListing, ManagedFailure> {
        unreachable!("one record is read")
    }
    fn terminal_census(&mut self) -> Result<soma::TerminalCensus, ManagedFailure> {
        Ok(soma::TerminalCensus::default())
    }
    fn release(&mut self, _: &InstanceId) -> Result<soma::MachineRelease, ManagedFailure> {
        unreachable!("the sweep releases")
    }
    fn stop(&mut self, _: soma::StopMachineRequest) -> Result<LifecycleOutcome, ManagedFailure> {
        unreachable!("an import stops nothing")
    }
    fn destroy(
        &mut self,
        _: soma::DestroyMachineRequest,
    ) -> Result<LifecycleOutcome, ManagedFailure> {
        unreachable!("an import destroys nothing")
    }
}

/// A runner's sandbox, or one from before owners were recorded, used to become the property of the
/// tenant an import over it named, although the import was refused.
#[test]
fn a_refused_import_makes_nobody_the_owner_of_a_sandbox_that_was_here_before_it() {
    let instance = InstanceId::new("6".repeat(32)).expect("instance");
    let tenant = identify(Some(TENANT)).expect("tenant");
    // Whether a sandbox was here, what the import answers and leaves, who owns it meanwhile, and
    // who owns it then.
    let refused = Err(CheckpointFailure::CaptureRefused);
    for (before, answer, after, meanwhile, then) in [
        (true, refused, true, Access::Unclaimed, Access::Unclaimed),
        // A repeat of the import that brought the sandbox, whose owner record is gone.
        (true, Ok(()), true, Access::Unclaimed, Access::Owner),
        (false, Ok(()), true, Access::Owner, Access::Owner),
        (false, refused, false, Access::Owner, Access::Unclaimed),
        // Refused once it had reserved the identity, which its tenant may then try again.
        (false, refused, true, Access::Owner, Access::Owner),
    ] {
        let mut host = Host {
            here: before,
            owners: Owners::in_memory(),
        };
        let access = |host: &Host| {
            host.owners
                .access(Resource::Sandbox, instance.as_str(), TENANT)
                .expect("access")
        };
        let ended = owned_by(&mut host, &instance, Some(&tenant), |host| {
            assert_eq!(access(host), meanwhile);
            host.here = after;
            answer
        });
        assert_eq!(ended.is_ok(), answer.is_ok());
        assert_eq!(access(&host), then, "{before} {answer:?} {after}");
    }
}
