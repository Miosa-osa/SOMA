//! A flow runner on a real pool of facades.

use std::{sync::Arc, time::Duration};

use super::{Engine, Fake, runner_on};
use crate::{
    envelope::ApiError,
    facade::SandboxFacade,
    runner::{backend::Backend, service::Runner},
};

/// A runner leasing from a real pool of `workers` facades, sharing the bounds the service gives
/// a pool that size with its loopback listener, as the service starts its own runner.
pub(in crate::runner::service) fn pooled_runner(engine: &Arc<Engine>, workers: usize) -> Runner {
    let pool = crate::pool::FacadePool::open(workers, || Ok::<_, ()>(Fake(Arc::clone(engine))))
        .expect("open the pool");
    let opener = move || {
        let lease = pool.acquire_timeout(Duration::from_millis(200));
        lease
            .map(|lease| Box::new(lease) as Box<dyn SandboxFacade>)
            .ok_or_else(|| ApiError::new(503, "runtime_busy", "no facade is free", true))
    };
    let creates = std::num::NonZeroUsize::new(workers).expect("a pool has a worker");
    let admission = crate::CreateAdmission::new(creates).with_workers(workers);
    let backend = Backend::new(Arc::new(opener)).sharing(&admission);
    runner_on(backend, r#""*""#, "null")
}
