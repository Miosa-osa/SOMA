use std::fmt;

use serde_json::Value;
use soma::{Capabilities, CpuTier, DirectCommand, MachineShape, OciImage};

use crate::{
    document,
    runner::{config::LaunchConfig, idle::MAX_IDLE_TIMEOUT_SECONDS, public_wire::PlatformError},
};

mod exec;
mod fields;
mod network;
mod run;
mod select;

use fields::{CREATE_FIELDS, UNSUPPORTED_CREATE_PARAMS};
use network::apply_network;
use select::{select_image, select_size};

pub(super) use exec::ExecParams;
pub(super) use network::EgressRequest;
pub(super) use run::RunCommand;

/// The create body fields the runner acts on.
#[derive(PartialEq, Eq)]
pub(super) struct CreateParams {
    pub(super) project_id: Option<String>,
    pub(super) timeout_seconds: u64,
    pub(super) idle_timeout_seconds: Option<u64>,
    /// Optional resolved Generation image when the create named a mapped `image`.
    pub(super) image: Option<OciImage>,
    /// The machine this create launches: the shape its `size` selected.
    pub(super) shape: MachineShape,
    /// The egress the create named in `network.egress`, if it named one.
    pub(super) egress: Option<EgressRequest>,
    /// Whether the sandbox is created with a denied network whose egress can be opened later.
    pub(super) windowed: bool,
    /// Requested CPU scheduling tier (`"shared"`, `"dedicated"`, or `"eco"`), when specified.
    pub(super) cpu_tier: Option<CpuTier>,
    /// Whether the create waits for the sandbox to be up before it answers.
    pub(super) wait_ready: bool,
    /// The command a create-and-run carries, already through every check the exec door makes.
    pub(super) run: Option<RunCommand>,
}

/// The command is not printed: a create's command is the caller's, and a debug print of it in a
/// test failure or a log line is a copy of it in a place it was not sent to.
impl fmt::Debug for CreateParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CreateParams")
            .field("project_id", &self.project_id)
            .field("timeout_seconds", &self.timeout_seconds)
            .field("idle_timeout_seconds", &self.idle_timeout_seconds)
            .field("image", &self.image)
            .field("shape", &self.shape)
            .field("egress", &self.egress)
            .field("windowed", &self.windowed)
            .field("cpu_tier", &self.cpu_tier)
            .field("wait_ready", &self.wait_ready)
            .field("run", &self.run.is_some())
            .finish()
    }
}

impl CreateParams {
    /// Accepts the bare prepared-sandbox create the fast lane served, and refuses the rest.
    pub(super) fn parse(
        body: &[u8],
        default_timeout: u64,
        launch: &LaunchConfig,
        shell_free_exec: bool,
    ) -> Result<Self, PlatformError> {
        let params = object(body)?;
        refuse_unknown_fields(&params)?;
        for name in UNSUPPORTED_CREATE_PARAMS {
            if !empty(params.get(name)) {
                return Err(PlatformError::unsupported(&format!(
                    "the `{name}` parameter"
                )));
            }
        }
        let (shape, size_image) = select_size(params.get("size"), launch)?;
        let image = select_image(params.get("image"), size_image, launch)?;
        let (shape, egress, windowed) = apply_network(shape, params.get("network"), launch)?;
        if params.get("persistent").is_some_and(truthy) {
            return Err(PlatformError::unsupported("persistent sandboxes"));
        }
        if params.get("auto_start").is_some_and(truthy) {
            return Err(PlatformError::unsupported("auto_start"));
        }
        if !matches!(
            params.get("runtime_profile").map(Value::as_str),
            None | Some(Some("soma"))
        ) {
            return Err(PlatformError::unsupported(
                "a runtime profile other than soma",
            ));
        }
        for (field, configured) in [
            ("cpu_count", u64::from(shape.vcpu_count())),
            ("memory_mb", shape.memory_mib()),
            ("disk_mb", shape.storage_mib()),
            ("disk_size_mb", shape.storage_mib()),
        ] {
            if let Some(requested) = params.get(field).filter(|value| !value.is_null())
                && requested.as_u64() != Some(configured)
            {
                return Err(PlatformError::unsupported(&format!(
                    "a `{field}` other than this runner's {configured}"
                )));
            }
        }
        let project_id = parse_project_id(params.get("project_id"))?;
        let timeout_seconds = parse_timeout(&params, default_timeout)?;
        let idle_timeout_seconds = parse_idle_timeout(params.get("idle_timeout_sec"))?;
        let cpu_tier = parse_cpu_tier(&params)?;
        let run = RunCommand::parse(&params, shell_free_exec)?;
        let wait_ready = wait_ready(&params)?;
        if run.is_some() && !wait_ready {
            return Err(PlatformError::invalid_param(
                "wait_ready",
                "a create that runs a command waits for its sandbox; send `wait_ready` as true or leave it out",
            ));
        }
        Ok(Self {
            project_id,
            timeout_seconds,
            idle_timeout_seconds,
            image,
            shape,
            egress,
            windowed,
            cpu_tier,
            wait_ready,
            run,
        })
    }
}

fn parse_project_id(value: Option<&Value>) -> Result<Option<String>, PlatformError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(project)) if project.is_empty() => Ok(None),
        // The control plane stores a project as a UUID and the journal carries this value to
        // it, so anything else is refused here instead of being journaled where it cannot be
        // stored. The canonical lower-case form is what the key feed's project scope lists.
        Some(Value::String(project)) => project_uuid(project)
            .map(Some)
            .ok_or_else(|| PlatformError::invalid_param("project_id", "project_id must be a UUID")),
        Some(_) => Err(PlatformError::invalid_param(
            "project_id",
            "project_id must be a UUID string",
        )),
    }
}

/// The canonical form of a hyphenated UUID, or `None` for anything else.
fn project_uuid(text: &str) -> Option<String> {
    let hyphenated = text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    hyphenated.then(|| text.to_ascii_lowercase())
}

fn parse_timeout(
    params: &serde_json::Map<String, Value>,
    default_timeout: u64,
) -> Result<u64, PlatformError> {
    let requested = params
        .get("timeout_sec")
        .filter(|value| !value.is_null())
        .or_else(|| params.get("timeout"));
    match requested {
        None | Some(Value::Null) => Ok(default_timeout),
        Some(value) => value
            .as_u64()
            .filter(|seconds| *seconds <= MAX_IDLE_TIMEOUT_SECONDS)
            .ok_or_else(|| {
                PlatformError::invalid_param(
                    "timeout",
                    "timeout must be an integer between 0 and 86400 seconds; 0 is no timeout",
                )
            }),
    }
}

fn parse_idle_timeout(value: Option<&Value>) -> Result<Option<u64>, PlatformError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|seconds| *seconds <= MAX_IDLE_TIMEOUT_SECONDS)
            .map(Some)
            .ok_or_else(|| {
                PlatformError::invalid_param(
                    "idle_timeout_sec",
                    "idle_timeout_sec must be an integer between 0 and 86400 seconds; 0 is no idle timeout",
                )
            }),
    }
}

/// Parses an optional `cpu_tier` create parameter (`"shared"`, `"dedicated"`, or `"eco"`).
fn parse_cpu_tier(
    params: &serde_json::Map<String, Value>,
) -> Result<Option<CpuTier>, PlatformError> {
    match params.get("cpu_tier") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(tier)) => CpuTier::parse(tier).map(Some).ok_or_else(|| {
            PlatformError::invalid_param(
                "cpu_tier",
                "cpu_tier must be \"shared\", \"dedicated\", or \"eco\"",
            )
        }),
        Some(_) => Err(PlatformError::invalid_param(
            "cpu_tier",
            "cpu_tier must be \"shared\", \"dedicated\", or \"eco\"",
        )),
    }
}

/// Whether a create waits for its sandbox to be up, read the way the platform reads its
/// booleans: absent or null is the synchronous answer that predates this field, and `true`,
/// `false`, `"true"`, `"1"`, `"false"` and `"0"` are the values a form or a query string sends.
fn wait_ready(params: &serde_json::Map<String, Value>) -> Result<bool, PlatformError> {
    match params.get("wait_ready") {
        None | Some(Value::Null) => Ok(true),
        Some(value) if truthy(value) => Ok(true),
        Some(value) if falsy(value) => Ok(false),
        Some(_) => Err(PlatformError::invalid_param(
            "wait_ready",
            "wait_ready must be a boolean",
        )),
    }
}

/// Refuses a top-level create field the platform does not define, naming it in the answer.
fn refuse_unknown_fields(params: &serde_json::Map<String, Value>) -> Result<(), PlatformError> {
    for name in params.keys() {
        if !CREATE_FIELDS.contains(&name.as_str()) {
            return Err(PlatformError::unknown_field(name));
        }
    }
    Ok(())
}

/// A JSON object body; an empty body is an empty object, as `decode_json_object("")` made it.
fn object(body: &[u8]) -> Result<serde_json::Map<String, Value>, PlatformError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(serde_json::Map::new());
    }
    match document::parse(body) {
        Some(Value::Object(map)) => Ok(map),
        _ => Err(PlatformError::new(
            400,
            "INVALID_JSON",
            "the request body must be a JSON object",
            false,
        )),
    }
}

/// `Handler.empty?/1`: absent, null, `""`, `[]`, `{}`, or `false`.
fn empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => true,
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(fields)) => fields.is_empty(),
        Some(_) => false,
    }
}

/// `Handler.truthy?/1`: `true`, `"true"`, or `"1"`.
fn truthy(value: &Value) -> bool {
    matches!(value, Value::Bool(true)) || matches!(value.as_str(), Some("true" | "1"))
}

/// `Handler.falsy?/1`: the values the platform reads as a `false` a human typed into a form.
fn falsy(value: &Value) -> bool {
    matches!(value, Value::Bool(false)) || matches!(value.as_str(), Some("false" | "0"))
}
