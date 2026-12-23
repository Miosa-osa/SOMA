use std::{
    io::BufReader,
    net::{TcpListener, TcpStream},
    num::NonZeroUsize,
    sync::Arc,
    thread,
    time::Duration,
};

mod tunnelled;

use tunnelled::serve_tunnel;

use crate::{
    admission::{CreateAdmission, CreatePermit, TurnPermit},
    envelope::{ApiError, failure_body},
    facade::SandboxFacade,
    handler::{handle, handle_prewarm},
    http::{incoming::Incoming, request::Request, response::Response},
    route::{Route, TransferRoute, resolve},
    tenant::{TENANT_HEADER, identify},
    tunnel::{TunnelPolicy, TunnelTable},
    version,
};

/// How long one connection may take in all to send a request's head, and again to send its body,
/// and how long it may accept nothing of its response.
///
/// A client that opens a socket and then stalls must not hold a thread and, more importantly,
/// must not hold an open runtime against the durable state store.
pub const CONNECTION_TIMEOUT: Duration = Duration::from_secs(60);
/// One connection cannot monopolize a worker forever, even when every request is valid.
const MAX_REQUESTS_PER_CONNECTION: usize = 16;
/// Connections served at once beside the tunnels, which have a limit of their own. It is well above
/// the largest facade pool, so it refuses only callers that hold connections without using them.
const MAX_REQUEST_CONNECTIONS: usize = 4_096;
/// How long the accept loop waits after a failed accept: a process out of descriptors or memory
/// stays so until connections end, and asking again at once would only spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Accepts connections until the listener is shut down, serving each on its own thread.
///
/// Machine starts are bounded by `admission`, as are the requests waiting for one sandbox or made
/// by one tenant; every other route is bounded only by the facade pool.
///
/// A thread per connection is the right shape here: every operation this service performs is a
/// blocking call into the local runtime, so an asynchronous runtime would spend its time on
/// blocking-pool handoffs and buy nothing. A connection over the bound is refused at once with
/// `503 connection_limit`.
///
/// # Errors
///
/// Returns the listener failure that ended the loop.
pub fn serve<M, F>(
    listener: &TcpListener,
    open_facade: M,
    admission: &CreateAdmission,
) -> std::io::Result<()>
where
    M: Fn() -> Result<F, ApiError> + Send + Sync + 'static,
    F: SandboxFacade + 'static,
{
    serve_with_tunnels(
        listener,
        open_facade,
        admission,
        &TunnelTable::new(TunnelPolicy::default()),
        soma_version::Build::unknown(),
    )
}

/// [`serve`], with the policy and limits guest-port tunnels are held to, and the identity of the
/// build that `GET /v1/version` reports.
///
/// The binary passes the identity it was compiled with, so this library never reads the commit
/// itself and does not recompile when only the commit changes.
///
/// # Errors
///
/// Returns the listener failure that ended the loop.
pub fn serve_with_tunnels<M, F>(
    listener: &TcpListener,
    open_facade: M,
    admission: &CreateAdmission,
    tunnels: &Arc<TunnelTable>,
    build: soma_version::Build,
) -> std::io::Result<()>
where
    M: Fn() -> Result<F, ApiError> + Send + Sync + 'static,
    F: SandboxFacade + 'static,
{
    let open_facade = Arc::new(open_facade);
    let limit = MAX_REQUEST_CONNECTIONS.saturating_add(tunnels.policy().total);
    let connections = CreateAdmission::new(NonZeroUsize::new(limit).unwrap_or(NonZeroUsize::MIN));
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            // The listener itself was shut down, so no later accept can succeed.
            Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => return Err(error),
            // Anything else is about one connection, or about what this process holds just now. It
            // must not end the service every running sandbox is reached through.
            Err(error) => {
                eprintln!("soma-api: a connection could not be accepted: {error}");
                thread::sleep(ACCEPT_BACKOFF);
                continue;
            }
        };
        let Some(connection) = connections.try_admit() else {
            refuse_connection(&stream);
            continue;
        };
        let open_facade = Arc::clone(&open_facade);
        let admission = admission.clone();
        let tunnels = Arc::clone(tunnels);
        // The join handle is dropped on purpose. A connection that outlives the accept loop has
        // nothing left to report to it, and joining here would serialize the whole service.
        let spawned = thread::Builder::new().spawn(move || {
            let _connection = connection;
            serve_connection(&stream, open_facade.as_ref(), &admission, &tunnels, &build);
        });
        if let Err(error) = spawned {
            eprintln!("soma-api: a connection could not be given a thread: {error}");
        }
    }
    Ok(())
}

/// Tells a connection over the bound so. The answer fits an empty socket buffer, so the accept loop
/// does not wait for the client to read it.
fn refuse_connection(stream: &TcpStream) {
    let error = ApiError::new(
        503,
        "connection_limit",
        "the service holds as many connections as it allows",
        true,
    );
    if stream.set_nonblocking(true).is_ok() {
        let response = Response::new(error.status(), failure_body("request", error));
        let _ignored = response.write_to(&mut &*stream);
    }
}

/// Serves a bounded sequence of framed requests on one connection.
///
/// The facade is opened only after the request parses. Opening it first would mean a malformed
/// request could still cost a state-store handle.
fn serve_connection<M, F>(
    stream: &TcpStream,
    open_facade: &M,
    admission: &CreateAdmission,
    tunnels: &Arc<TunnelTable>,
    build: &soma_version::Build,
) where
    M: Fn() -> Result<F, ApiError>,
    F: SandboxFacade,
{
    if stream.set_write_timeout(Some(CONNECTION_TIMEOUT)).is_err()
        || stream.set_nodelay(true).is_err()
    {
        return;
    }
    let mut reader = BufReader::new(Incoming::new(stream));
    for request_index in 0..MAX_REQUESTS_PER_CONNECTION {
        let refuse = |error: ApiError| {
            let response = Response::new(error.status(), failure_body("request", error));
            let _ignored = response.write_to(&mut &*stream);
        };
        reader.get_ref().allow(Some(CONNECTION_TIMEOUT));
        let mut request = match Request::read_head_from(&mut reader) {
            Ok(request) => request,
            Err(error) => return refuse(error),
        };
        // A request that needs an API version this build does not serve is refused before any
        // route runs, so it never reaches a handler that would answer it differently.
        if let Some(refusal) = version::negotiate(&request) {
            let _ignored = refusal.write_to(&mut &*stream);
            return;
        }
        if let Ok(Route::CheckpointTransfer(transfer)) = resolve(&request)
            && !crate::transfer::from_loopback(stream)
        {
            let refused = ApiError::not_found();
            let response = Response::new(
                refused.status(),
                failure_body(transfer.operation(), refused),
            );
            let _ignored = response.write_to(&mut &*stream);
            return;
        }
        // A received checkpoint artifact is far larger than any JSON body: it is streamed from the
        // connection into its import stage, never read into memory, and ends the connection.
        if let Ok(Route::CheckpointTransfer(TransferRoute::Receive(import, artifact))) =
            resolve(&request)
        {
            reader.get_ref().allow(None);
            crate::transfer::serve_receive(&mut reader, &request, &import, artifact);
            return;
        }
        reader.get_ref().allow(Some(CONNECTION_TIMEOUT));
        if let Err(error) = request.read_body_from(&mut reader) {
            return refuse(error);
        }
        if let Ok(Route::CheckpointTransfer(TransferRoute::Export)) = resolve(&request) {
            crate::transfer::serve_export(stream, &request, open_facade);
            return;
        }
        if let Ok(Route::Tunnel(instance_id, port)) = resolve(&request) {
            // A tunnel takes the connection over: nothing else is read from it as HTTP.
            serve_tunnel(
                &reader,
                &request,
                open_facade,
                tunnels,
                (&instance_id, port),
            );
            return;
        }
        let keep_alive = request.keep_alive() && request_index + 1 < MAX_REQUESTS_PER_CONNECTION;
        let response = if matches!(resolve(&request), Ok(Route::Prewarm(_))) {
            // Needs no facade: see the route's documentation.
            handle_prewarm(&request)
        } else if matches!(resolve(&request), Ok(Route::Version)) {
            version::handle_version(&request, build)
        } else {
            match admit(&request, admission) {
                Ok(_permit) => match open_facade() {
                    Ok(mut facade) => handle(&mut facade, &request),
                    Err(error) => Response::new(error.status(), failure_body("request", error)),
                },
                Err(busy) => busy,
            }
        };
        let written = if keep_alive {
            response.write_keep_alive_to(&mut &*stream)
        } else {
            response.write_to(&mut &*stream)
        };
        if written.is_err() || !keep_alive {
            return;
        }
    }
}

/// The places one request holds for as long as it is served.
#[derive(Default)]
struct Permits {
    _create: Option<CreatePermit>,
    _turn: Option<TurnPermit>,
}

/// Holds the places a request needs for as long as it is served, or refuses it at once.
///
/// Every route that starts a machine takes a create's place, and every route that waits for a
/// sandbox's turn takes one of that sandbox's. Only an identified request is counted. Anything
/// else, including a create the handler is about to refuse as unidentified, passes with no permit,
/// so a caller learns it is unidentified before it learns anything about this runner's load.
fn admit(request: &Request, admission: &CreateAdmission) -> Result<Permits, Response> {
    let (Ok(tenant), Ok(route)) = (identify(request.header(TENANT_HEADER)), resolve(request))
    else {
        return Ok(Permits::default());
    };
    let operation = route.operation();
    match &route {
        Route::CreateSandbox
        | Route::ForkSandbox(_)
        | Route::RestoreSandbox(_)
        | Route::ResumeSuspension(_) => {
            let create = admission.try_admit().ok_or_else(|| {
                let busy = CreateAdmission::busy();
                // Zero, because the refusal says nothing about when this runner frees up: the
                // caller should go to another runner now rather than wait for this one.
                Response::new(busy.status(), failure_body(operation, busy)).with_retry_after(0)
            })?;
            Ok(Permits {
                _create: Some(create),
                _turn: None,
            })
        }
        Route::RunCommand(instance)
        | Route::Filesystem(instance, _)
        | Route::Terminal(instance, _) => {
            let turn = admission
                .turns()
                .try_admit(&tenant, instance)
                .map_err(|busy| Response::new(busy.status(), failure_body(operation, busy)))?;
            Ok(Permits {
                _create: None,
                _turn: Some(turn),
            })
        }
        _ => Ok(Permits::default()),
    }
}
