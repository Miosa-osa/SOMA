//! Captures one prepared entry's snapshot so later launches restore instead of cold booting.
//!
//! Cold booting a Generation costs hundreds of milliseconds on the request path. A snapshot taken
//! once, at the guest agent's disconnected repair point, lets every later launch resume a machine
//! that is already through kernel boot and userspace init.
//!
//! The source machine is booted with **no launch page**, so it reaches the repair point with no
//! Instance identity, no session, and no key anywhere in guest memory. That is what makes the
//! captured object safe to share across every Instance restored from it.
//!
//! The source machine runs in the jail of the host's sandboxes (ADR 0120), and this program only
//! opens its files and publishes what was written. It takes `SOMA_JAIL_CGROUP_ROOT`,
//! `SOMA_JAIL_ROOT_PARENT` and `SOMA_VMM_BINARY` as `soma-api` does, and refuses without them
//! unless `SOMA_CAPTURE_JAIL=0` says that the host has no jail.
//!
//! The snapshot is written to `<entry>/snapshot/`, beside the `store/` the Candidate describes.
//!
//! Usage:
//!
//! ```text
//! capture_snapshot <prepared-entry> [memory_mib]
//! capture_snapshot --check-jail
//! ```
//!
//! The second form captures nothing and says whether a capture would be refused for its jail, for
//! a script to ask before it compiles an image.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::path::PathBuf;

// The example target root resolves child modules under `examples/`, so the two halves of this
// program are named by explicit path rather than by the usual sibling-directory rule.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "capture_snapshot/capture.rs"]
mod capture;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "capture_snapshot/publish.rs"]
mod publish;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use capture::run;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const MIB: u64 = 1024 * 1024;

fn main() {
    if soma_version::version_requested(std::env::args_os()) {
        print!(
            "{}",
            soma_version::report(
                "capture_snapshot",
                &soma_version::build!(),
                &soma_version::Speaks::default(),
            )
        );
        return;
    }
    capture();
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn capture() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.is_empty() || arguments.len() > 2 {
        eprintln!("usage: capture_snapshot <prepared-entry> [memory_mib] | --check-jail");
        std::process::exit(2);
    }
    if arguments == ["--check-jail"] {
        if let Err(error) = soma_local::capture_place() {
            eprintln!("capture_snapshot: {error}");
            std::process::exit(1);
        }
        return;
    }
    // A jailed worker from another build is refused, which needs this one's to compare with.
    soma_local::declare_build(&soma_version::build!());
    let entry = PathBuf::from(&arguments[0]);
    let memory_mib = arguments
        .get(1)
        .map_or(Ok(1024), |value| value.parse::<u64>())
        .unwrap_or(1024);
    if let Err(error) = run(&entry, memory_mib) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn capture() {
    eprintln!("capture_snapshot requires Linux x86_64 with KVM");
    std::process::exit(2);
}
