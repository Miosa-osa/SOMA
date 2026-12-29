use serde::Deserialize;
use soma::{
    BackendFailure, BackendFailureKind, OciDigest, OciPlatform, ResolutionObservation,
    ResolutionRequest, WorkloadIdentity,
};

use super::DockerBackend;
use super::command::{CONTROL_TIMEOUT, command, command_interruptible};

/// The only OCI architecture this host can execute through Docker without emulation.
///
/// Docker Desktop on Apple Silicon and Docker Engine on `x86_64` run their native Linux
/// architecture; any other image platform is rejected rather than silently emulated.
#[cfg(target_arch = "x86_64")]
const HOST_OCI_ARCHITECTURE: Option<&str> = Some("amd64");
#[cfg(target_arch = "aarch64")]
const HOST_OCI_ARCHITECTURE: Option<&str> = Some("arm64");
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const HOST_OCI_ARCHITECTURE: Option<&str> = None;

pub(super) struct DockerPreparedWorkload {
    /// The daemon's immutable identity of the image that was inspected, not the tag it came by.
    pub(super) image: String,
    pub(super) identity: WorkloadIdentity,
}

#[derive(Deserialize)]
struct ImageInspection {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Os")]
    os: String,
    #[serde(rename = "Architecture")]
    architecture: String,
    #[serde(rename = "Variant")]
    variant: Option<String>,
    #[serde(rename = "RepoDigests", default)]
    repo_digests: Vec<String>,
}

impl DockerBackend {
    pub(in crate::backend) fn resolve(
        &mut self,
        request: ResolutionRequest<'_>,
    ) -> Result<ResolutionObservation<Box<dyn std::any::Any + Send>>, BackendFailure> {
        let operation = request.operation_id();
        self.clocks.elapsed_ns(operation);
        let image = request.image().as_str().to_owned();
        let Some(architecture) = HOST_OCI_ARCHITECTURE else {
            return Err(self.failure(operation, BackendFailureKind::Unsupported));
        };
        let platform = format!("linux/{architecture}");
        let pulled =
            command_interruptible(&["pull", "--platform", &platform, &image], CONTROL_TIMEOUT);
        // An image that cannot be pulled may still be here, under a tag no registry serves.
        let inspected = command(
            &["image", "inspect", "--format", "{{json .}}", &image],
            CONTROL_TIMEOUT,
        );
        if !inspected.succeeded() {
            let kind = if pulled.succeeded() {
                BackendFailureKind::WorkloadRejected
            } else {
                BackendFailureKind::Unavailable
            };
            return Err(self.failure(operation, kind));
        }
        let record: ImageInspection = serde_json::from_slice(&inspected.stdout.bytes)
            .map_err(|_| self.failure(operation, BackendFailureKind::WorkloadRejected))?;
        if record.os != "linux" || record.architecture != architecture {
            return Err(self.failure(operation, BackendFailureKind::WorkloadRejected));
        }
        // An image without one is refused: its ID names its configuration, not a manifest.
        let digest = record
            .repo_digests
            .iter()
            .find_map(|value| value.split_once('@').map(|(_, digest)| digest))
            .ok_or_else(|| self.failure(operation, BackendFailureKind::WorkloadRejected))?;
        let manifest = OciDigest::parse(digest.to_owned())
            .map_err(|_| self.failure(operation, BackendFailureKind::WorkloadRejected))?;
        let platform = OciPlatform::new(
            "linux",
            architecture,
            record.variant.filter(|value| !value.is_empty()),
        )
        .map_err(|_| self.failure(operation, BackendFailureKind::WorkloadRejected))?;
        let identity = WorkloadIdentity::new(manifest, platform, None);
        let prepared = DockerPreparedWorkload {
            image: record.id,
            identity: identity.clone(),
        };
        Ok(ResolutionObservation::new(
            operation.clone(),
            request.source_fingerprint().clone(),
            identity,
            Box::new(prepared),
            self.clocks.elapsed_ns(operation),
        ))
    }
}
