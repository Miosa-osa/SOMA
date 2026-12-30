use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use soma::{
    CpuTier, DirectCommand, ExecuteMachineRequest, ExecutionLimits, InstanceId,
    LaunchMachineRequest, MachineName, MachineShape, OciImage, OperationId,
};

use crate::envelope::ApiError;

mod control;
mod network;

pub use control::ControlBody;
pub use network::{Egress, NetworkBody, NetworkEcho};

/// One portable extra data volume attached to a sandbox during `POST /v1/sandboxes`.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraVolumeSpec {
    /// Hex-encoded 16-byte volume identity.
    pub volume_id: String,
    /// Target extra-volume slot (`0..=3`, mapping to `/dev/vdd..vdg` and `/mnt/volumes/0..3`).
    pub slot: u8,
    /// Provisioned byte size (4 KiB-aligned, 4 MiB..=1 TiB; `0` preserves an existing volume's size).
    #[serde(default)]
    pub size_bytes: u64,
    /// Mount both the host block device and guest ext4 filesystem read-only.
    #[serde(default)]
    pub read_only: bool,
}

/// The body of a create-sandbox request.
///
/// `shape`, `name`, `instance_id`, and `operation_id` deserialize straight into the portable
/// facade's own types, so their validation is the facade's validation and cannot drift. `image`
/// arrives as a string only because `OciImage` publishes a parser rather than a deserializer;
/// the parser is still what accepts or rejects it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent optional create flags"
)]
pub struct CreateSandboxBody {
    pub image: String,
    /// The durable volume this start must bind, when the caller knows it.
    ///
    /// A first launch names none and the host creates the volume; a start of a stopped sandbox
    /// names the volume it persisted, so the machine is built over exactly that file and the
    /// launch is refused when the host disagrees about which volume this Instance owns.
    #[serde(default)]
    pub volume_id: Option<String>,
    #[serde(default)]
    pub shape: Option<MachineShape>,
    #[serde(default)]
    pub name: Option<MachineName>,
    #[serde(default)]
    pub instance_id: Option<InstanceId>,
    #[serde(default)]
    pub operation_id: Option<OperationId>,
    /// Opt-in writeback mode for the ephemeral private overlay disk (no host `fdatasync` on guest
    /// flush). Never applies to durable volumes or the immutable root.
    #[serde(default)]
    pub ephemeral_writeback: bool,
    /// Opt-in transparent hugepages (`MADV_HUGEPAGE`) for guest RAM on dedicated compute VMs.
    #[serde(default)]
    pub huge_pages: bool,
    /// Optional CPU tier (`"shared"`, `"dedicated"`, or `"eco"`).
    #[serde(default)]
    pub cpu_tier: Option<String>,
    /// Disables the machine host's idle shutdown ceiling for always-on sandboxes (ADR 0079).
    #[serde(default)]
    pub keep_alive: bool,
    /// Refuses with `409 prepared_pool_short`, or `422 prepared_not_offered` on a host that never
    /// serves the request from its pool, unless a prepared machine serves it (ADR 0090, 0102).
    #[serde(default)]
    pub require_prepared: bool,
    /// The egress by name; it replaces the network of `shape.capabilities` (ADR 0096).
    #[serde(default)]
    pub network: Option<NetworkBody>,
    /// Optional portable extra data volumes (`VolumeKind::Data`, slots `0..=3`) attached on launch.
    #[serde(default)]
    pub extra_volumes: Vec<ExtraVolumeSpec>,
}

/// The body of a run-command request.
///
/// The command is split into executable and arguments exactly as `DirectCommand` requires. There
/// is no shell string field, because the facade never interposes a shell and accepting one would
/// promise a behavior the engine does not have.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCommandBody {
    pub executable: String,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default)]
    pub limits: Option<ExecutionLimits>,
    /// Standard input for the command, base64 encoded, at most [`soma::MAX_STDIN_BYTES`] decoded.
    ///
    /// A script longer than one argument may be run as `sh -s` with the script here.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Environment variables for this execution only.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub operation_id: Option<OperationId>,
}

impl CreateSandboxBody {
    /// Converts the parsed body into the facade's launch request.
    ///
    /// # Errors
    ///
    /// Returns a 400 refusal when the image reference or generated identity is not acceptable to
    /// the facade.
    pub fn into_facade(self) -> Result<(InstanceId, LaunchMachineRequest), ApiError> {
        let image = OciImage::parse(self.image)
            .map_err(|_| ApiError::invalid("the image reference is not a valid OCI reference"))?;
        let instance_id = match self.instance_id {
            Some(instance_id) => instance_id,
            None => generated_instance_id()?,
        };
        let operation_id = operation_id(self.operation_id)?;
        let shape = self.shape.unwrap_or_else(default_shape);
        let shape = NetworkBody::shaped(self.network, shape)?;
        let cpu_tier = match self.cpu_tier.as_deref() {
            None => CpuTier::Shared,
            Some(tier) => CpuTier::parse(tier).ok_or_else(|| {
                ApiError::invalid("cpu_tier must be \"shared\", \"dedicated\", or \"eco\"")
            })?,
        };
        let mut request =
            LaunchMachineRequest::new(operation_id, instance_id.clone(), image, shape)
                .with_ephemeral_writeback(self.ephemeral_writeback)
                .with_huge_pages(self.huge_pages)
                .with_cpu_tier(cpu_tier)
                .with_keep_alive(self.keep_alive)
                .with_require_prepared(self.require_prepared);
        if let Some(name) = self.name {
            request = request.with_name(name);
        }
        if self.network.is_some_and(|named| named.windowed) {
            request = request.with_windowed_egress();
        }
        Ok((instance_id, request))
    }
}

impl RunCommandBody {
    /// Converts the parsed body into the facade's execute request.
    ///
    /// # Errors
    ///
    /// Returns a 400 refusal when the command violates the facade's direct-command bounds.
    pub fn into_facade(self, instance_id: InstanceId) -> Result<ExecuteMachineRequest, ApiError> {
        // A command that is merely too big gets its own answer. It is a property of the request,
        // it never succeeds on retry, and a caller that read it as an outage would retry forever.
        if too_large(&self.executable, &self.arguments) {
            return Err(ApiError::new(
                413,
                "command_too_large",
                "the command is larger than the runtime carries: the executable may be at most \
                 4096 bytes, each argument at most 32768 bytes, and the whole command 65459; send \
                 larger payloads on standard input or as a file",
                false,
            ));
        }
        let command = DirectCommand::new(self.executable, self.arguments).map_err(|_| {
            ApiError::invalid(
                "the command must name an absolute executable within the facade's bounds",
            )
        })?;
        let stdin = match self.stdin {
            None => Vec::new(),
            Some(encoded) => {
                let stdin = STANDARD
                    .decode(encoded)
                    .map_err(|_| ApiError::invalid("the stdin field is not valid base64"))?;
                if stdin.len() > soma::MAX_STDIN_BYTES {
                    return Err(ApiError::new(
                        413,
                        "stdin_too_large",
                        "standard input may be at most 32768 bytes",
                        false,
                    ));
                }
                stdin
            }
        };
        let context = soma::CommandContext::new(self.env.into_iter().collect(), None, None, stdin)
            .map_err(|_| ApiError::invalid("the command context is not acceptable"))?;
        let command = command.with_context(context).map_err(|_| {
            ApiError::invalid("the command with this context does not fit one record")
        })?;
        let limits = self.limits.unwrap_or_else(default_limits);
        Ok(ExecuteMachineRequest::new(
            operation_id(self.operation_id)?,
            instance_id,
            command,
            limits,
        ))
    }
}

/// Whether a command breaks one of the size bounds, as opposed to being malformed.
fn too_large(executable: &str, arguments: &[String]) -> bool {
    let total = arguments.iter().fold(executable.len(), |total, argument| {
        total.saturating_add(2).saturating_add(argument.len())
    });
    executable.len() > DirectCommand::MAX_EXECUTABLE_BYTES
        || arguments
            .iter()
            .any(|argument| argument.len() > DirectCommand::MAX_ARGUMENT_BYTES)
        || total > DirectCommand::MAX_AGGREGATE_BYTES
}

/// Parses an instance id taken from a request path.
///
/// # Errors
///
/// Returns a 404 refusal rather than a 400, because a path segment that cannot be an instance id
/// can never name an existing sandbox, and reporting it as absent leaks nothing about which ids
/// do exist.
pub fn path_instance_id(segment: &str) -> Result<InstanceId, ApiError> {
    InstanceId::new(segment).map_err(|_| {
        ApiError::new(
            404,
            "machine_not_found",
            "sandbox instance was not found",
            false,
        )
    })
}

/// Takes the caller's operation identity, or mints one.
///
/// # Errors
///
/// Returns a 500 refusal only if a generated identity is rejected by the facade.
pub fn operation_id(supplied: Option<OperationId>) -> Result<OperationId, ApiError> {
    match supplied {
        Some(operation_id) => Ok(operation_id),
        None => OperationId::new(uuid::Uuid::new_v4().simple().to_string()).map_err(|_| {
            ApiError::internal("a generated operation identity was rejected by the facade")
        }),
    }
}

fn generated_instance_id() -> Result<InstanceId, ApiError> {
    InstanceId::new(uuid::Uuid::new_v4().simple().to_string())
        .map_err(|_| ApiError::internal("a generated instance identity was rejected by the facade"))
}

/// The shape used when a caller does not state one, matching the CLI's published defaults.
fn default_shape() -> MachineShape {
    MachineShape::new(
        MachineShape::DEFAULT_VCPU_COUNT,
        MachineShape::DEFAULT_MEMORY_MIB,
        MachineShape::DEFAULT_STORAGE_MIB,
    )
    .expect("the facade's own default shape is valid")
}

/// The limits used when a caller does not state them, matching the CLI's published defaults.
fn default_limits() -> ExecutionLimits {
    ExecutionLimits::new(
        ExecutionLimits::DEFAULT_TIMEOUT_MS,
        ExecutionLimits::DEFAULT_MAX_OUTPUT_BYTES,
    )
    .expect("the facade's own default limits are valid")
}

#[cfg(test)]
mod tests;
