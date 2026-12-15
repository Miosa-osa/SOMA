//! Host-local OCI layout or rootfs tar compilation and KVM snapshot certification.

use std::{
    env, fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use soma::GenerationId;
use soma_generation::{
    PreparedBundleSource, PreparedCompileHost, PreparedCompileInput, PreparedCompileRequest,
    PreparedCompileShape, PreparedPublishOutcome, compile_prepared_candidate,
    publish_prepared_bundle,
};

use super::super::INCOMING;
use super::map_generation_error;
use crate::prepared_publish::{PublishPreparedError, PublishPreparedRequest};

const KERNEL_ENV: &str = "SOMA_PREPARE_KERNEL";
const KERNEL_CONFIG_ENV: &str = "SOMA_PREPARE_KERNEL_CONFIG";
const GUEST_AGENT_ENV: &str = "SOMA_PREPARE_GUEST_AGENT";
const EARLY_INIT_ENV: &str = "SOMA_PREPARE_EARLY_INIT";
const EROFS_TOOLS_ENV: &str = "SOMA_EROFS_TOOLS";
const E2FSPROGS_ENV: &str = "SOMA_E2FSPROGS";
const CAPTURE_BIN_ENV: &str = "SOMA_CAPTURE_SNAPSHOT_BIN";

static NEXT_COMPILE_STAGE: AtomicU64 = AtomicU64::new(0);

struct CompileStage {
    path: PathBuf,
}

impl CompileStage {
    fn create(root: &Path) -> Result<Self, PublishPreparedError> {
        let incoming = root.join(INCOMING);
        if fs::symlink_metadata(&incoming).is_err() {
            fs::create_dir(&incoming).map_err(|_| {
                PublishPreparedError::StoreUnavailable(
                    "failed to create .incoming directory in prepared store".to_owned(),
                )
            })?;
            let _ = fs::set_permissions(&incoming, fs::Permissions::from_mode(0o700));
        }
        let seq = NEXT_COMPILE_STAGE.fetch_add(1, Ordering::Relaxed);
        let path = incoming.join(format!("compile-{}-{seq}", std::process::id()));
        fs::create_dir(&path).map_err(|_| {
            PublishPreparedError::StoreUnavailable(
                "failed to create private compilation staging directory".to_owned(),
            )
        })?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).map_err(|_| {
            let _ = fs::remove_dir_all(&path);
            PublishPreparedError::StoreUnavailable(
                "failed to restrict permissions on compilation staging directory".to_owned(),
            )
        })?;
        Ok(Self { path })
    }
}

impl Drop for CompileStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct HostCompilePaths {
    kernel: PathBuf,
    kernel_config: PathBuf,
    early_init: PathBuf,
    guest_agent: PathBuf,
    erofs_tools: PathBuf,
    e2fsprogs: PathBuf,
    capture_bin: PathBuf,
}

impl HostCompilePaths {
    fn from_environment() -> Result<Self, PublishPreparedError> {
        let kernel = require_env_path(KERNEL_ENV)?;
        let kernel_config = require_env_path(KERNEL_CONFIG_ENV)?;
        let guest_agent = require_env_path(GUEST_AGENT_ENV)?;
        let early_init = env::var_os(EARLY_INIT_ENV)
            .filter(|v| !v.is_empty())
            .map_or_else(|| guest_agent.clone(), PathBuf::from);
        let erofs_tools = require_env_path(EROFS_TOOLS_ENV)?;
        let e2fsprogs = require_env_path(E2FSPROGS_ENV)?;
        let capture_bin = resolve_capture_binary()?;
        Ok(Self {
            kernel,
            kernel_config,
            early_init,
            guest_agent,
            erofs_tools,
            e2fsprogs,
            capture_bin,
        })
    }
}

pub(super) fn compile_and_publish(
    root: &Path,
    request: &PublishPreparedRequest,
    expected_id: Option<&GenerationId>,
) -> Result<PreparedPublishOutcome, PublishPreparedError> {
    let paths = HostCompilePaths::from_environment()?;
    let stage = CompileStage::create(root)?;
    let input = if let Some(path) = request.oci_layout_path.as_deref() {
        PreparedCompileInput::OciLayout(Path::new(path))
    } else if let Some(path) = request.rootfs_tar_path.as_deref() {
        PreparedCompileInput::RootfsTar(Path::new(path))
    } else {
        return Err(PublishPreparedError::InvalidSource(
            "compile request requires oci_layout_path or rootfs_tar_path".to_owned(),
        ));
    };
    let defaults = PreparedCompileShape::default();
    let shape = PreparedCompileShape {
        vcpus: request.vcpus.unwrap_or(defaults.vcpus),
        memory_mib: request.memory_mib.unwrap_or(defaults.memory_mib),
        ceiling_mib: request.ceiling_mib,
        disk_mib: request.disk_mib.unwrap_or(defaults.disk_mib),
        compiler_policy: request.compiler_policy,
        ttl_seconds: request.ttl_seconds.unwrap_or(defaults.ttl_seconds),
    };
    let host = PreparedCompileHost {
        kernel: &paths.kernel,
        kernel_config: &paths.kernel_config,
        early_init: &paths.early_init,
        guest_agent: &paths.guest_agent,
        erofs_tools: &paths.erofs_tools,
        e2fsprogs: &paths.e2fsprogs,
    };
    let compiled = compile_prepared_candidate(
        &stage.path,
        &PreparedCompileRequest {
            reference: &request.reference,
            input,
            shape,
        },
        &host,
    )
    .map_err(|error| map_generation_error(&request.reference, &error))?;

    let status = Command::new(&paths.capture_bin)
        .arg(&stage.path)
        .arg(compiled.memory_mib.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| {
            PublishPreparedError::CompileFailed(format!(
                "snapshot certification tool could not be launched: {error}"
            ))
        })?;
    if !status.status.success() {
        let stderr = String::from_utf8_lossy(&status.stderr);
        let summary = stderr.lines().last().unwrap_or("capture_snapshot failed");
        return Err(PublishPreparedError::CompileFailed(format!(
            "snapshot certification failed: {summary}"
        )));
    }
    publish_prepared_bundle(
        root,
        &request.reference,
        expected_id,
        &PreparedBundleSource::Directory(&stage.path),
    )
    .map_err(|error| map_generation_error(&request.reference, &error))
}

fn require_env_path(name: &str) -> Result<PathBuf, PublishPreparedError> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            PublishPreparedError::CompilerUnavailable(format!(
                "{name} is not configured on this host"
            ))
        })
}

fn resolve_capture_binary() -> Result<PathBuf, PublishPreparedError> {
    if let Some(explicit) = env::var_os(CAPTURE_BIN_ENV).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Ok(path);
        }
        return Err(PublishPreparedError::CompilerUnavailable(format!(
            "{CAPTURE_BIN_ENV} does not point to an executable file"
        )));
    }
    if let Ok(current) = env::current_exe()
        && let Some(sibling) = current.parent().map(|dir| dir.join("capture_snapshot"))
        && sibling.is_file()
    {
        return Ok(sibling);
    }
    Err(PublishPreparedError::CompilerUnavailable(format!(
        "{CAPTURE_BIN_ENV} is not configured and no sibling capture_snapshot binary was found"
    )))
}
