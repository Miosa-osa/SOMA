use std::{env, net::TcpListener, process, sync::Arc, time::Duration};

use soma_api::{
    ApiError, CREATE_ADMISSION_ENV, CreateAdmission, FacadePool, LocalFacade, SandboxFacade,
    owners::Owners,
    retention,
    runner::{self, RunnerConfig},
    serve_with_tunnels,
    tunnel::{TunnelPolicy, TunnelTable},
};
use soma_local::{BackendSelection, LocalRuntimeConfig};

#[path = "main/options.rs"]
mod options;
#[path = "main/sizing.rs"]
mod sizing;

use options::Options;

const POOL_WAIT_TIMEOUT: Duration = Duration::from_secs(1);
/// How long the start waits for every sandbox to confirm its egress denied.
const EGRESS_RECOVERY_PATIENCE: Duration = Duration::from_secs(30);
/// How long the start waits for a Host Runtime that is still settling its ledger.
const HOST_RUNTIME_PATIENCE: Duration = Duration::from_secs(60);

/// The argument the runtime re-enters this executable with to hold one machine.
///
/// It is the same word the command line uses, because the runtime names it and both binaries
/// must answer to whatever the runtime names.
const MACHINE_HOST: &str = "machine-host";

fn main() {
    if soma_version::version_requested(env::args_os()) {
        print!(
            "{}",
            soma_api::version::version_report(&soma_version::build!())
        );
        return;
    }
    // Every process of this binary, the machine host included, holds workers of this build only.
    soma_local::declare_build(&soma_version::build!());
    process::exit(run());
}

/// Starts the public runner on facades leased from the request pool, or answers the exit status.
///
/// A runner whose machines would need a network this host cannot give is refused first, by the
/// key that asked for it, so the configuration fails here rather than every create (SOMA#56).
fn start_runner(
    config: RunnerConfig,
    pool: &FacadePool<LocalFacade>,
    admission: &CreateAdmission,
) -> Result<(), i32> {
    let Some(lease) = pool.acquire_timeout(POOL_WAIT_TIMEOUT) else {
        eprintln!("soma-api: the local sandbox runtime could not be opened");
        return Err(69);
    };
    if let Some(key) = config
        .launch
        .unservable_network(|policy| lease.serves_network(policy))
    {
        eprintln!(
            "soma-api: {key} gives the runner's machines a network this host cannot serve; set \
             it to false, or give this host an egress broker"
        );
        return Err(78);
    }
    drop(lease);
    let runner_pool = pool.clone();
    let opener: runner::FacadeOpener = Arc::new(move || {
        runner_pool
            .acquire_timeout(POOL_WAIT_TIMEOUT)
            .map(|lease| Box::new(lease) as Box<dyn SandboxFacade>)
            .ok_or_else(runtime_busy)
    });
    // One set of bounds for both surfaces: they lease from the same pool, so a call waiting for
    // a sandbox's turn, or a read waiting in a guest, counts the same whichever listener it
    // arrived on.
    runner::spawn(config, opener, admission)
        .map(drop)
        .map_err(|error| {
            eprintln!("soma-api: the public runner could not start: {error}");
            74
        })
}

/// Binds the listener once the Host Runtime serves or its time is over, or answers the exit status.
///
/// Bound after the wait, so that a caller is refused meanwhile rather than left unanswered.
fn listen(options: &Options) -> Result<TcpListener, i32> {
    if matches!(
        options.backend,
        BackendSelection::Auto | BackendSelection::Kvm
    ) {
        soma_local::await_host_runtime(HOST_RUNTIME_PATIENCE);
    }
    TcpListener::bind(&options.listen).map_err(|_| {
        eprintln!("soma-api: could not bind {}", options.listen);
        74
    })
}

fn run() -> i32 {
    // A machine host is not a request this service serves: it becomes the process that holds one
    // sandbox. The runtime starts one by re-entering this executable, so every binary that opens
    // a hosted runtime has to answer here, before any listener exists. Without it this service
    // can create no sandbox at all: the host it spawns would be a copy of itself parsing
    // `machine-host` as an option it does not have.
    let mut arguments = env::args().skip(1);
    if let Some(first) = arguments.next()
        && first == MACHINE_HOST
    {
        if arguments.next().is_some() {
            eprintln!("soma-api: usage: soma-api {MACHINE_HOST}");
            return 64;
        }
        return soma_local::host_machine();
    }
    let Some(options) = Options::parse(env::args().skip(1)) else {
        eprintln!(
            "soma-api: usage: soma-api [--listen ADDR] [--backend auto|kvm|macos|docker] \
             [--runtime PATH] [--state-root PATH] [--workers COUNT] [--runner-config PATH]"
        );
        return 64;
    };
    let Some(admission) =
        CreateAdmission::from_setting(env::var(CREATE_ADMISSION_ENV).ok().as_deref())
    else {
        eprintln!("soma-api: {CREATE_ADMISSION_ENV} must be a positive integer");
        return 78;
    };
    let admission = admission.with_workers(options.workers);
    // The public runner is configured before anything is opened, so a broken configuration
    // stops the service before it holds a single facade or sterile host.
    let runner_config = match options.runner_config.as_deref().map(RunnerConfig::load) {
        None => None,
        Some(Ok(config)) => Some(config),
        Some(Err(error)) => {
            eprintln!("soma-api: {error}");
            return 78;
        }
    };
    // The runner launches this one image, so a prune never removes the entry it launches from.
    if let Some(config) = &runner_config {
        soma_local::pin_launch_reference(&config.launch.image);
    }
    let tunnels = match TunnelPolicy::from_env() {
        Ok(policy) => TunnelTable::new(policy),
        Err(variable) => {
            eprintln!("soma-api: {variable} is not usable");
            return 78;
        }
    };
    let listener = match listen(&options) {
        Ok(listener) => listener,
        Err(code) => return code,
    };
    let Ok(config) = LocalRuntimeConfig::discover(
        options.backend,
        options.runtime.clone(),
        options.state_root.clone(),
    ) else {
        eprintln!("soma-api: the local sandbox runtime configuration is invalid");
        return 78;
    };
    let config = config.with_hosted_machines(true);
    if matches!(
        options.backend,
        BackendSelection::Auto | BackendSelection::Kvm
    ) && soma_local::start_prewarm(config.state_root(), options.workers).is_err()
    {
        eprintln!("soma-api: sterile machine hosts could not be prepared");
        return 69;
    }
    let Ok(pool) = FacadePool::open(options.workers, || LocalFacade::open(config.clone())) else {
        eprintln!("soma-api: the local sandbox runtime could not be opened");
        return 69;
    };
    // Before either listener accepts a request, so that no window this process opens is taken
    // for one a previous process left open.
    let egress_sweep = recover_egress(pool.clone());
    if let Some(config) = runner_config
        && let Err(code) = start_runner(config, &pool, &admission)
    {
        return code;
    }
    soma_api::autosize::adopt_legacy(config.state_root());
    let restored =
        soma_api::autosize::remember_in(config.state_root().join(soma_api::autosize::SAVED_FILE));
    if restored > 0 {
        eprintln!("soma-api: automatic sizing restored for {restored} sandbox(es)");
    }
    sizing::start(&pool);
    if !start_record_sweep(pool.clone(), config.state_root()) || !start_egress_sweep(egress_sweep) {
        return 71;
    }
    report_ownerless(&pool);
    eprintln!(
        "soma-api: listening on {} (at most {} concurrent creates)",
        options.listen,
        admission.limit()
    );
    let open_facade = move || {
        pool.acquire_timeout(POOL_WAIT_TIMEOUT)
            .ok_or_else(runtime_busy)
    };
    let build = soma_version::build!();
    // Read once here so the first `GET /v1/version` does not wait for the hash.
    let _ = soma_api::version::running_executable_digest();
    if serve_with_tunnels(&listener, open_facade, &admission, &tunnels, build).is_err() {
        eprintln!("soma-api: the listener stopped accepting connections");
        return 74;
    }
    0
}

/// Makes the lock files of the owner records now, because a state root that has filled up by the
/// time a sweep runs takes no new file.
fn prepare_owner_locks(state_root: &std::path::Path) {
    if let Err(error) = Owners::under_state_root(state_root).prepare_locks() {
        eprintln!("soma-api: WARNING: the locks of the owner records are not all there: {error}");
    }
}

/// Names every sandbox a tenant cannot reach because no owner record names it.
fn report_ownerless(pool: &FacadePool<LocalFacade>) {
    let Some(mut facade) = pool.acquire_timeout(POOL_WAIT_TIMEOUT) else {
        eprintln!("soma-api: WARNING: sandbox owners could not be checked at start");
        return;
    };
    match soma_api::handler::ownerless(&mut *facade) {
        Ok(ownerless) => {
            for id in &ownerless {
                eprintln!(
                    "soma-api: WARNING: sandbox {} has no owner record, so every tenant reads it \
                     as absent until the platform records its owner",
                    id.as_str()
                );
            }
        }
        Err(_) => eprintln!("soma-api: WARNING: sandbox owners could not be checked at start"),
    }
}

/// Starts the sweep that releases terminal records (SOMA#127).
///
/// Records are released on the same rule whichever surface created them, so the sweep runs with
/// or without the runner, on facades leased from the request pool.
fn start_record_sweep(pool: FacadePool<LocalFacade>, state_root: &std::path::Path) -> bool {
    prepare_owner_locks(state_root);
    let started = retention::spawn(move || {
        pool.acquire_timeout(POOL_WAIT_TIMEOUT)
            .map(|lease| Box::new(lease) as Box<dyn SandboxFacade>)
    });
    if started.is_err() {
        eprintln!("soma-api: the terminal record sweep could not start");
    }
    started.is_ok()
}

/// Asks every sandbox on the host to deny its egress, which closes the windows a previous
/// process left open, and waits for the answers before anything is served.
///
/// A runtime that can hold no window is asked nothing and waited for not at all. On one that
/// can, a sandbox that never confirms delays the start by the whole of
/// [`EGRESS_RECOVERY_PATIENCE`].
fn recover_egress(pool: FacadePool<LocalFacade>) -> soma_api::egress::Sweep {
    let sweep = soma_api::egress::Sweep::new(move || {
        pool.acquire_timeout(POOL_WAIT_TIMEOUT)
            .map(|lease| Box::new(lease) as Box<dyn SandboxFacade>)
    });
    if !sweep.recover(EGRESS_RECOVERY_PATIENCE) {
        eprintln!(
            "soma-api: WARNING: not every sandbox confirmed its egress denied at start; the \
             rest are possibly open and are asked again while requests are served"
        );
    }
    sweep
}

/// Starts the sweep that closes each egress window as it runs out.
///
/// A window nothing would close is an open network, so a service that cannot start the sweep
/// does not start.
fn start_egress_sweep(sweep: soma_api::egress::Sweep) -> bool {
    let started = sweep.spawn();
    if started.is_err() {
        eprintln!("soma-api: the egress window sweep could not start");
    }
    started.is_ok()
}

const fn runtime_busy() -> ApiError {
    ApiError::new(
        503,
        "runtime_busy",
        "the local sandbox runtime is at its bounded request capacity",
        true,
    )
}
