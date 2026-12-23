use std::time::Duration;

use soma::BackendKind;

use super::command::{COMMAND, CONTROL_OUTPUT_LIMIT};
use super::process;
use crate::backend::{BackendProbe, LocalFailure, LocalFailureKind};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(in crate::backend) fn is_available() -> bool {
    process::run(
        COMMAND,
        &[
            "info".to_owned(),
            "--format".to_owned(),
            "{{.ServerVersion}}".to_owned(),
        ],
        Duration::from_secs(5),
        CONTROL_OUTPUT_LIMIT,
    )
    .is_ok_and(|result| result.succeeded())
}

pub(in crate::backend) fn probe() -> Result<BackendProbe, LocalFailure> {
    let result = process::run(
        COMMAND,
        &[
            "version".to_owned(),
            "--format".to_owned(),
            "{{.Server.Version}}".to_owned(),
        ],
        Duration::from_secs(5),
        CONTROL_OUTPUT_LIMIT,
    )
    .map_err(|_| LocalFailure::new(LocalFailureKind::BackendUnavailable))?;
    if !result.succeeded() {
        return Err(LocalFailure::new(LocalFailureKind::BackendUnavailable));
    }
    let version = String::from_utf8_lossy(&result.stdout.bytes)
        .trim()
        .to_owned();
    Ok(BackendProbe {
        backend: BackendKind::DockerContainer,
        runtime_version: format!("docker-{version}"),
        production_ready: false,
    })
}
