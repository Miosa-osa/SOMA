use std::path::PathBuf;

use clap::Parser as _;
use rmcp::ServiceExt as _;

#[derive(clap::Parser)]
#[command(
    name = "soma-mcp",
    about = "Serve the bounded SOMA sandbox MCP interface over stdio"
)]
struct Arguments {
    /// Explicit Apple container executable. This always wins over discovery.
    #[arg(long, value_name = "PATH")]
    runtime: Option<PathBuf>,

    /// Explicit durable state root shared with the soma CLI.
    #[arg(long, value_name = "PATH")]
    state_root: Option<PathBuf>,

    /// The only backend tool calls may use. Docker is refused unless it is named here.
    ///
    /// Without it, a call that leaves the backend open on macOS gets an Apple virtual machine.
    /// That differs from `soma --backend auto`, which picks Docker there when its daemon answers,
    /// so a sandbox `soma` launched on Docker that way is reached only with `--backend docker`.
    /// A sandbox launched here through an open call on macOS is an Apple virtual machine, and
    /// `soma` reaches it with `--backend macos` whenever Docker's daemon answers.
    #[arg(long, value_enum, value_name = "BACKEND")]
    backend: Option<Backend>,
}

/// The backends an operator can fix for the whole server.
#[derive(Clone, Copy, clap::ValueEnum)]
enum Backend {
    /// One KVM virtual machine per sandbox.
    Kvm,
    /// One Apple virtual machine per sandbox, for development.
    Macos,
    /// One container per sandbox on a shared kernel, for development.
    Docker,
}

impl From<Backend> for soma_mcp::BackendTarget {
    fn from(backend: Backend) -> Self {
        match backend {
            Backend::Kvm => Self::Kvm,
            Backend::Macos => Self::Macos,
            Backend::Docker => Self::Docker,
        }
    }
}

/// The hidden first argument that turns this executable into a machine host.
///
/// A managed launch starts a host by re-executing the binary it is already running, so every
/// executable that can launch a machine has to be able to hold one. Serving it here rather than
/// as a clap subcommand keeps it out of the MCP surface entirely: it is not a tool, it has no
/// schema, and no protocol session ever reaches it.
const MACHINE_HOST: &str = "machine-host";

#[tokio::main]
async fn main() {
    if soma_version::version_requested(std::env::args_os()) {
        let speaks = soma_version::Speaks {
            api: None,
            protocols: soma_local::PROTOCOLS,
        };
        print!(
            "{}",
            soma_version::report("soma-mcp", &soma_version::build!(), &speaks)
        );
        return;
    }
    // Every process of this binary, the machine host included, holds workers of this build only.
    soma_local::declare_build(&soma_version::build!());
    let mut invocation = std::env::args_os().skip(1);
    if invocation.next().as_deref() == Some(std::ffi::OsStr::new(MACHINE_HOST)) {
        let socket = invocation.next().unwrap_or_default();
        std::process::exit(soma_local::host_machine(Some(std::path::Path::new(
            &socket,
        ))));
    }
    let arguments = Arguments::parse();
    let mut runtime = soma_mcp::LocalToolRuntime::new(arguments.runtime, arguments.state_root);
    if let Some(backend) = arguments.backend {
        runtime = runtime.with_backend(backend.into());
    }
    let server = soma_mcp::SomaMcpServer::new(runtime);
    let result = server.serve(soma_mcp::bounded_stdio()).await;
    match result {
        Ok(service) => {
            if let Err(error) = service.waiting().await {
                eprintln!("soma-mcp: protocol session failed: {error}");
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("soma-mcp: failed to start stdio session: {error}");
            std::process::exit(1);
        }
    }
}
