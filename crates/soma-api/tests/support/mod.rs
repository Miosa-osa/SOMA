use std::collections::BTreeMap;
use std::io::Cursor;

use soma::{
    BackendFailureKind, DestroyMachineRequest, ExecuteMachineRequest, ExecutionReceipt,
    FileMachineRequest, InspectMachineRequest, LaunchMachineRequest, MachineState, ManagedFailure,
    ManagedStateError, PtyMachineRequest, SandboxEntry, StopMachineRequest,
};
use soma_api::{
    CommandOutcome, FileOutcome, LifecycleOutcome, Request, SandboxFacade, SandboxSnapshot,
    SandboxStorage, TerminalOutcome, TunnelFailure, handle,
};

pub mod checkpoints;
pub mod egress;
pub mod egress_host;
mod filesystem;
pub mod held_pool;
mod terminal;

use filesystem::answer_for;

pub use terminal::Session;

/// The instance id carried by the retained receipt these tests replay.
pub const FIXTURE_INSTANCE_ID: &str = "89db112753324c3e890ef78b74381aa5";

/// A real receipt captured from a live KVM run, retained under `tests/fixtures`.
///
/// A recorded receipt is used rather than a hand-built one because the facade validates receipts
/// on the way in, so a fabricated document would only prove that the fixture is wrong.
const RECEIPT: &str = include_str!("../fixtures/receipt.json");

#[must_use]
pub fn receipt() -> ExecutionReceipt {
    serde_json::from_str(RECEIPT).expect("the retained receipt is a valid execution receipt")
}

/// What the fake facade should do when the handler reaches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Succeed,
    NotFound,
    Conflict,
    /// The record is between two states: a launch or a teardown has not finished.
    BetweenStates,
    /// Another operation still held the sandbox when the facade stopped waiting for it.
    TurnBusy,
    /// The backend holds no machine a later call could address, which is what a macOS host does.
    Unsupported,
    /// The machine's worker died: an inspection reads it as stopped.
    Lost,
    /// The guest shut its machine down from inside: an inspection reads it as stopped.
    ShutDownByGuest,
}

/// Which facade call the handler made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Launch,
    Inspect,
    Execute,
    File,
    Terminal,
    List,
    Stop,
    Destroy,
    Tunnel(u16),
    Resize(soma_api::ResizeRequest),
}

/// A facade that answers from a retained receipt and records what it was asked to do.
///
/// It exists so every route can be proved without KVM, and so a test can assert that a refused
/// route never reached the engine at all.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact a test sets or reads"
)]
pub struct FakeFacade {
    mode: Mode,
    pub calls: Vec<Call>,
    /// The standard input of the last command it was asked to run.
    pub last_stdin: Vec<u8>,
    pub last_environment: Vec<(String, String)>,
    hosts_addressable_sandboxes: bool,
    /// A flat in-memory filesystem, so every filesystem route can be proved without KVM.
    files: BTreeMap<Vec<u8>, Vec<u8>>,
    /// The one terminal session, for the same reason.
    session: Option<Session>,
    /// What an enumeration answers with.
    sandboxes: Vec<SandboxEntry>,
    /// Records an enumeration found but could not decode.
    unreadable: Vec<soma::UnreadableRecord>,
    /// Why a tunnel is refused; `None` connects it to an echoing guest.
    tunnel_failure: Option<TunnelFailure>,
    /// What a resize answers; `None` is a backend that cannot resize.
    resize_outcome: Option<soma_api::ResizeOutcome>,
    /// What happens elsewhere in the service while the host works on the next resize.
    pub resize_meanwhile: Option<Box<dyn FnOnce() + Send>>,
    /// What happens elsewhere while the host daemon works on the next volume operation, and
    /// what the daemon then refuses that operation with, if anything.
    pub volume_meanwhile: Option<Box<dyn FnOnce() -> Option<soma_hostd::FailureCode> + Send>>,
    /// What the host daemon answers when a start asks for the volume of an Instance.
    binding: Option<soma_api::volumes::VolumeBinding>,
    /// Every Instance whose volume a start asked about.
    pub volume_calls: Vec<String>,
    /// The volume attachment the last launch carried.
    pub launched_volume: Option<soma::VolumeAttachment>,
    /// Whether the last launch asked to disable the host idle ceiling.
    pub launched_keep_alive: bool,
    /// The CPU scheduling tier the last launch carried.
    pub launched_cpu_tier: soma::CpuTier,
    /// The volume the host answers that this Instance owns.
    pub owned: Option<soma_api::volumes::OwnedVolume>,
    /// The host daemon asked in place of `owned` for the volume an Instance owns.
    pub volume_daemon: Option<soma_api::volumes::VolumeClient>,
    /// How the next suspension ends its sandbox; without it one is refused.
    pub suspends: Option<storage::Suspends>,
    /// The sandboxes the record sweep finds ended.
    pub ended: Vec<soma::InstanceId>,
    /// Every volume operation the routes asked for, by name.
    pub volume_operations: Vec<&'static str>,
    /// The volume an attach bound and the Instance it named, as the host daemon records it.
    pub volume_bound: Option<(String, String)>,
    /// Whether the sandbox has no running machine to resize.
    pub stopped: bool,
    /// The tenant of the one suspension this facade holds.
    pub suspended_for: Option<&'static str>,
    /// Runs the record sweep's release of the launching identity in the middle of its launch.
    pub swept_while_launching: bool,
    /// What happens elsewhere in the service while the next launch is at work, and what that
    /// launch then fails with, if anything.
    pub launch_meanwhile: Option<Box<dyn FnOnce() -> Option<ManagedFailure> + Send>>,
    /// Which tenant owns each sandbox and volume, as the routes recorded it.
    pub owners: soma_api::owners::Owners,
    pub checkpoints: checkpoints::CheckpointFake,
    pub egress: egress::EgressFake,
    /// The failure the next command answers with, as an engine reported it.
    pub command_failure: Option<ManagedFailure>,
    /// The failure the next stop answers with, as an engine reported it.
    pub stop_failure: Option<ManagedFailure>,
    /// What the next command waits for before it answers, as a command that takes its time.
    pub command_running: Option<Box<dyn FnOnce() + Send>>,
    /// How the sandbox behind the terminal routes is occupied.
    pub terminal: TerminalMode,
    /// Optional host capacity reported by `GET /v1/capacity`.
    host_capacity: Option<soma_local::capacity::HostCapacity>,
}

/// What a terminal call meets at the sandbox.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalMode {
    /// The call is answered at once.
    #[default]
    Prompt,
    /// Another operation holds the sandbox, so a call that bounds its wait for the turn gives up
    /// as the engine does.
    TurnHeld,
    /// A read waits out its `wait_ms`, as a guest with nothing to say does.
    Silent,
}

impl FakeFacade {
    #[must_use]
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            calls: Vec::new(),
            last_stdin: Vec::new(),
            last_environment: Vec::new(),
            hosts_addressable_sandboxes: true,
            files: BTreeMap::new(),
            session: None,
            sandboxes: Vec::new(),
            unreadable: Vec::new(),
            tunnel_failure: None,
            resize_outcome: None,
            resize_meanwhile: None,
            volume_meanwhile: None,
            binding: None,
            volume_calls: Vec::new(),
            launched_volume: None,
            launched_keep_alive: false,
            launched_cpu_tier: soma::CpuTier::Shared,
            owned: None,
            volume_daemon: None,
            suspends: None,
            ended: Vec::new(),
            volume_operations: Vec::new(),
            volume_bound: None,
            stopped: false,
            suspended_for: None,
            swept_while_launching: false,
            launch_meanwhile: None,
            owners: soma_api::owners::Owners::in_memory(),
            checkpoints: checkpoints::CheckpointFake::default(),
            egress: egress::EgressFake::default(),
            command_failure: None,
            stop_failure: None,
            command_running: None,
            terminal: TerminalMode::default(),
            host_capacity: None,
        }
    }

    /// A facade whose host answers that this Instance owns this volume, in this state.
    #[must_use]
    pub fn with_owned_volume(mut self, volume: &str, state: &'static str) -> Self {
        self.owned = Some(soma_api::volumes::OwnedVolume {
            volume: volume.to_owned(),
            state,
        });
        self
    }

    /// A facade whose host daemon has this volume attached to the Instance it is asked about.
    #[must_use]
    pub fn with_volume_binding(mut self, volume: &str, path: &str) -> Self {
        self.binding = Some(soma_api::volumes::VolumeBinding {
            volume: volume.to_owned(),
            path: std::path::PathBuf::from(path),
            size_class_gib: 10,
            fsck: soma_api::volumes::FsckReport::from_codes(1, 0),
        });
        self
    }

    /// A facade whose sandboxes resize with `outcome`.
    #[must_use]
    pub fn resizing(mut self, outcome: soma_api::ResizeOutcome) -> Self {
        self.resize_outcome = Some(outcome);
        self
    }

    /// A facade reporting `capacity` on `GET /v1/capacity`.
    #[must_use]
    pub fn with_capacity(mut self, capacity: soma_local::capacity::HostCapacity) -> Self {
        self.host_capacity = Some(capacity);
        self
    }

    /// A facade whose tunnels are refused with `failure`.
    #[must_use]
    pub const fn refusing_tunnels(mut self, failure: TunnelFailure) -> Self {
        self.tunnel_failure = Some(failure);
        self
    }

    /// A facade whose durable state holds exactly these sandboxes.
    #[must_use]
    pub fn holding(mut self, sandboxes: Vec<SandboxEntry>) -> Self {
        self.sandboxes = sandboxes;
        self
    }

    /// A facade whose enumeration also names records the store could not decode.
    #[must_use]
    pub fn with_unreadable(mut self, unreadable: Vec<soma::UnreadableRecord>) -> Self {
        self.unreadable = unreadable;
        self
    }

    /// A facade whose backend keeps the machine in the process that created it.
    #[must_use]
    pub fn without_addressable_sandboxes(mut self) -> Self {
        self.hosts_addressable_sandboxes = false;
        self
    }

    fn record(&mut self, call: Call) -> Result<(), ManagedFailure> {
        self.calls.push(call);
        match self.mode {
            Mode::Succeed | Mode::Lost | Mode::ShutDownByGuest => Ok(()),
            Mode::NotFound => Err(ManagedFailure::State(ManagedStateError::MachineNotFound)),
            Mode::Conflict => Err(ManagedFailure::State(ManagedStateError::OperationConflict)),
            Mode::BetweenStates => Err(ManagedFailure::State(ManagedStateError::RecoveryRequired)),
            Mode::TurnBusy => Err(ManagedFailure::StateStore(
                soma::StateStoreFailureKind::Conflict,
            )),
            Mode::Unsupported => Err(ManagedFailure::Backend(BackendFailureKind::Unsupported)),
        }
    }

    fn lifecycle(&mut self, call: Call) -> Result<LifecycleOutcome, ManagedFailure> {
        self.record(call)?;
        let receipt = receipt();
        Ok(LifecycleOutcome {
            instance_id: receipt.instance_id().clone(),
            receipt,
        })
    }
}

/// Drives one raw HTTP request through the parser, the router, and the handler.
///
/// The whole path is exercised rather than the handler alone, so a test that names a route names
/// the bytes a client would actually send to reach it.
#[must_use]
pub fn call(facade: &mut FakeFacade, raw: &str) -> (u16, serde_json::Value) {
    let mut reader = Cursor::new(raw.as_bytes().to_vec());
    let request = Request::read_from(&mut reader).expect("the fixture request parses");
    let response = handle(facade, &request);
    let body =
        serde_json::from_slice(&response.body).expect("every response body is a JSON envelope");
    (response.status, body)
}

/// Builds a raw HTTP request carrying a tenant identity.
#[must_use]
pub fn identified(method: &str, path: &str, body: &str) -> String {
    request_with_headers(method, path, "x-soma-tenant: soma-platform\r\n", body)
}

/// Builds a raw HTTP request from the platform that states the API version it was written for.
#[must_use]
pub fn stating(version: &str, method: &str, path: &str, body: &str) -> String {
    let headers = format!("x-soma-tenant: soma-platform\r\nsoma-api-version: {version}\r\n");
    request_with_headers(method, path, &headers, body)
}

/// Builds a raw HTTP request carrying the identity of one named tenant.
#[must_use]
pub fn as_tenant(tenant: &str, method: &str, path: &str, body: &str) -> String {
    request_with_headers(method, path, &format!("x-soma-tenant: {tenant}\r\n"), body)
}

/// Builds a raw HTTP request with no tenant identity at all.
#[must_use]
pub fn anonymous(method: &str, path: &str, body: &str) -> String {
    request_with_headers(method, path, "", body)
}

fn request_with_headers(method: &str, path: &str, headers: &str, body: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nhost: localhost\r\n{headers}content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A guest port reached through the broker: speaks first, then echoes until told to `quit`.
///
/// The returned end is what the facade hands the service; the thread behind the other end plays
/// the broker's connected socket to the guest's service.
#[cfg(unix)]
#[must_use]
pub fn echo_guest(port: u16) -> std::os::unix::net::UnixStream {
    use std::io::{Read, Write};
    let (service, guest) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
    std::thread::spawn(move || {
        let mut guest = guest;
        if guest
            .write_all(format!("guest port {port} ready\n").as_bytes())
            .is_err()
        {
            return;
        }
        let mut buffer = [0_u8; 4096];
        loop {
            match guest.read(&mut buffer) {
                Ok(0) | Err(_) => return,
                Ok(read) => {
                    if buffer[..read].starts_with(b"quit") {
                        return;
                    }
                    if guest.write_all(&buffer[..read]).is_err() {
                        return;
                    }
                }
            }
        }
    });
    service
}

mod impls;
mod storage;
