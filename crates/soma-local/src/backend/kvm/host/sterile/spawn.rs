//! Building one machine host: the process, and for a primed one its restored identity-free VM.

use std::{
    io::BufReader,
    os::fd::{AsFd as _, OwnedFd},
    os::unix::net::UnixStream,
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
    let executable = std::env::current_exe()
        .map_err(|_| SpawnFailure::at("the running executable is unknown"))?;
    let (handoff, child_input) =
        UnixStream::pair().map_err(|_| SpawnFailure::at("no socket pair for the machine host"))?;
    let child = Command::new(executable)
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
