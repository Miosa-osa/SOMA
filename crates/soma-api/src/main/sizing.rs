//! The automatic sizing of this service, over the machines of this host.

use std::sync::Arc;

use soma_api::{
    FacadePool, LocalFacade, ResizeFailure, ResizeOutcome, ResizeRequest, SandboxFacade as _,
};

use super::POOL_WAIT_TIMEOUT;

/// The machines of this host as the automatic sizing asks them. A machine's host may keep whoever
/// asks it waiting for minutes, so only the store of records is asked through a leased facade.
struct SizedMachines {
    resizer: soma_local::Resizer,
    pool: FacadePool<LocalFacade>,
}

impl soma_api::autosize::Machines for SizedMachines {
    fn resize(
        &self,
        instance: &soma::InstanceId,
        request: ResizeRequest,
    ) -> Result<ResizeOutcome, ResizeFailure> {
        self.resizer.resize(instance, request)
    }

    fn holds(&self, instance: &soma::InstanceId) -> Option<bool> {
        let mut facade = self.pool.acquire_timeout(POOL_WAIT_TIMEOUT)?;
        facade.holds(instance).ok()
    }
}

/// Starts the automatic sizing controller.
pub(super) fn start(pool: &FacadePool<LocalFacade>) {
    let machines = pool
        .acquire_timeout(POOL_WAIT_TIMEOUT)
        .map(|facade| SizedMachines {
            resizer: facade.automatic_resizer(),
            pool: pool.clone(),
        });
    let started = machines.map(|machines| soma_api::autosize::spawn(Arc::new(machines)));
    if !matches!(started, Some(Ok(_))) {
        eprintln!("soma-api: automatic sizing could not start");
    }
}
