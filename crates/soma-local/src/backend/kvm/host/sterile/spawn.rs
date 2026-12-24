//! Building one machine host: the process, and for a primed one its restored identity-free VM.

use std::{
    io::BufReader,
    os::fd::{AsFd as _, OwnedFd},
    os::unix::{net::UnixStream, process::CommandExt as _},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use soma::BackendFailureKind;

use super::{PrewarmPlan, SterileHost};
use crate::backend::kvm::host::{
    channel,
    wire::{InitialWire, PrewarmReady, PrewarmWire},
};

/// How long a retiring primed machine host gets to reconcile its jail on stdin EOF before SIGKILL.
const RETIRE_GRACE: Duration = Duration::from_secs(2);
/// Polling interval while waiting for a retiring machine host to finish cleanup.
const RETIRE_POLL: Duration = Duration::from_millis(5);

/// The image this process runs, which the kernel opens through the process and not by its path.
///
/// An upgrade that renames a new file over the running one leaves this process no path that still
/// names its own image, and a host of another build may not understand what it is sent.
const RUNNING_IMAGE: &str = "/proc/self/exe";

pub(super) fn spawn(plan: Option<&PrewarmPlan>) -> Result<SterileHost, BackendFailureKind> {
    spawn_explained(plan).map_err(|failure| failure.kind)
}

/// Why a machine host could not be built: the typed kind a launch maps, and the step that failed.
pub(super) struct SpawnFailure {
    pub(super) kind: BackendFailureKind,
    pub(super) reason: String,
}

impl SpawnFailure {
    pub(super) fn at(step: &str) -> Self {
        Self {
            kind: BackendFailureKind::Unavailable,
            reason: step.to_owned(),
        }
    }
}

/// Where a machine host's diagnostics go: the file `SOMA_MACHINE_HOST_LOG` names, appended to,
/// or nowhere. A host answers in typed kinds, so this is the only place a reason is written.
fn host_log() -> Stdio {
    std::env::var_os("SOMA_MACHINE_HOST_LOG")
        .and_then(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
        })
        .map_or_else(Stdio::null, Stdio::from)
}

pub(super) fn spawn_explained(plan: Option<&PrewarmPlan>) -> Result<SterileHost, SpawnFailure> {
    let (handoff, child_input) =
        UnixStream::pair().map_err(|_| SpawnFailure::at("no socket pair for the machine host"))?;
    let child = Command::new(RUNNING_IMAGE)
        // The name this process was started under, so a process listing still says whose it is.
        .arg0(std::env::args_os().next().unwrap_or_else(|| "soma".into()))
        .arg("machine-host")
        .stdin(Stdio::from(OwnedFd::from(child_input)))
        .stdout(Stdio::piped())
        .stderr(host_log())
        .spawn()
        .map_err(|_| SpawnFailure::at("the machine host process could not be started"))?;
    let mut host = SterileHost {
        child,
        handoff,
        output: None,
        primed: None,
    };
    if let Some(plan) = plan
        && let Err(failure) = prime(&mut host, plan)
    {
        retire(host);
        return Err(failure);
    }
    Ok(host)
}

/// Gracefully retires one sterile host: closes its handoff channel first so a primed host wakes
/// on stdin EOF and reconciles its jail, cgroup v2 leaf, and empty jail root cleanly before any
/// fallback `SIGKILL`.
pub(super) fn retire(mut host: SterileHost) {
    let was_primed = host.output.is_some();
    drop(host.handoff);
    drop(host.output);
    if was_primed {
        reap_gracefully(&mut host.child, RETIRE_GRACE);
    } else {
        terminate(&mut host.child);
    }
}

/// Waits up to `grace` for `child` to exit cleanly before falling back to `SIGKILL`.
pub(in crate::backend::kvm::host) fn reap_gracefully(child: &mut Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => thread::sleep(RETIRE_POLL),
            _ => {
                terminate(child);
                return;
            }
        }
    }
}

pub(super) fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn prime(host: &mut SterileHost, plan: &PrewarmPlan) -> Result<(), SpawnFailure> {
    let (manifest, artifacts) = plan
        .prepared
        .handoff()
        .map_err(|_| SpawnFailure::at("the prepared Generation could not be opened for handoff"))?;
    let borrowed = artifacts
        .iter()
        .map(std::fs::File::as_fd)
        .collect::<Vec<_>>();
    soma_supervise::send_descriptors(host.handoff.as_fd(), &borrowed).map_err(|_| {
        SpawnFailure::at("the machine host did not accept the artifact descriptors")
    })?;
    channel::write_line(
        &mut host.handoff,
        &InitialWire::Prewarm(PrewarmWire {
            // Read here rather than captured when the target was installed, because the set is
            // learned from launches that happened after it was.
            warm: super::warm_for(&plan.key())
                .into_iter()
                .map(super::super::wire::HeadSpanWire::from)
                .collect(),
            reference: plan.prepared.reference.clone(),
            generation_id: plan.prepared.id.clone(),
            manifest,
            memory_mib: plan.memory_mib,
        }),
    )
    .map_err(|()| SpawnFailure::at("the machine host did not accept the prewarm request"))?;
    let output = host
        .child
        .stdout
        .take()
        .ok_or_else(|| SpawnFailure::at("the machine host has no output channel"))?;
    let mut output = BufReader::new(output);
    match channel::read_line(&mut output) {
        Some(PrewarmReady::Prepared) => {}
        Some(PrewarmReady::Refused) => {
            return Err(SpawnFailure::at(
                "the machine host refused to restore this Generation at this memory",
            ));
        }
        None => {
            // No answer: say whether the process is gone, and how, because that is the evidence.
            let reason = match host.child.try_wait() {
                Ok(Some(status)) => format!("the machine host exited before answering ({status})"),
                _ => "the machine host closed its channel without answering".to_owned(),
            };
            return Err(SpawnFailure::at(&reason));
        }
    }
    host.output = Some(output);
    host.primed = Some(plan.key());
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::{spawn_explained, terminate};

    /// The second name of this binary, so that nothing but its process ever replaces that name.
    const COPY: &str = "soma-copy";

    /// Does something only in the process the next test starts under that name.
    #[test]
    #[ignore = "started by the next test, under another name of this binary"]
    fn spawns_after_its_own_file_was_replaced() {
        let own = std::env::current_exe().expect("this name");
        if own.file_name() != Some(COPY.as_ref()) {
            return;
        }
        let next = own.with_extension("next");
        std::fs::write(&next, b"the next release").expect("written beside it");
        std::fs::rename(&next, &own).expect("renamed over the running file");
        let mut host = spawn_explained(None)
            .unwrap_or_else(|failure| panic!("no machine host: {}", failure.reason));
        terminate(&mut host.child);
    }

    /// An upgrade that renames the new binary into place does not stop the running one from
    /// starting machine hosts, and they are of its own build.
    #[test]
    fn a_machine_host_starts_after_the_binary_was_renamed_over() {
        // A link and not a copy: the kernel does not start a file that is open for writing, and a
        // child another test forks meanwhile holds the descriptor a copy is written through.
        let binary = std::env::current_exe().expect("this binary");
        let beside = binary.parent().expect("its directory");
        let directory = tempfile::tempdir_in(beside).expect("a directory");
        let copy = directory.path().join(COPY);
        std::fs::hard_link(&binary, &copy).expect("a second name");
        let ran = Command::new(&copy)
            .args(["--ignored", "spawns_after_its_own_file_was_replaced"])
            .output()
            .expect("it runs under that name");
        let said = String::from_utf8_lossy(&ran.stdout);
        assert!(ran.status.success() && said.contains("1 passed"), "{said}");
    }
}
