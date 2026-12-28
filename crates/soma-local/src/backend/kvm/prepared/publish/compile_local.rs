//! Host-local OCI layout or rootfs tar compilation and KVM snapshot certification.

use std::{
    env,
    fs::{self, File},
    os::unix::fs::{DirBuilderExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use soma::{GenerationId, OciDigest};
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

/// Names tried before giving up on finding an unused staging directory.
const MAX_STAGE_ATTEMPTS: u64 = 1024;

struct CompileStage {
    path: PathBuf,
    /// Held for as long as this compilation lives: the publisher reclaims any stage under
    /// `.incoming` whose lock it can take.
    _lease: File,
}

impl CompileStage {
    fn create(root: &Path) -> Result<Self, PublishPreparedError> {
        let incoming = root.join(INCOMING);
        // Another publisher may be making it at this moment, and either one's will do.
        match fs::DirBuilder::new().mode(0o700).create(&incoming) {
            Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(stage_error(
                    "failed to create .incoming directory in prepared store",
                ));
            }
            _ => {}
        }
        if !fs::symlink_metadata(&incoming).is_ok_and(|made| made.is_dir()) {
            return Err(stage_error(
                ".incoming inside prepared store is not a directory",
            ));
        }
        // Creation and locking happen under the `.incoming` lock, which reclamation also takes,
        // so no publisher ever sees this directory before it is held.
        let _incoming_lock = File::open(&incoming)
            .and_then(|lock| lock.lock().map(|()| lock))
            .map_err(|_| stage_error(".incoming exclusive lock could not be acquired"))?;
        let path = create_unused_stage(&incoming)?;
        let lease = File::open(&path)
            .ok()
            .filter(|lease| lease.try_lock().is_ok())
            .filter(|_| fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).is_ok());
        let Some(lease) = lease else {
            let _ = fs::remove_dir_all(&path);
            return Err(stage_error(
                "failed to lock and restrict the compilation staging directory",
            ));
        };
        Ok(Self {
            path,
            _lease: lease,
        })
    }
}

/// Creates a stage under an unused name; a name left behind by a killed process is skipped.
fn create_unused_stage(incoming: &Path) -> Result<PathBuf, PublishPreparedError> {
    for _ in 0..MAX_STAGE_ATTEMPTS {
        let seq = NEXT_COMPILE_STAGE.fetch_add(1, Ordering::Relaxed);
        let path = incoming.join(format!("compile-{}-{seq}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => break,
        }
    }
    Err(stage_error(
        "failed to create private compilation staging directory",
    ))
}

fn stage_error(detail: &str) -> PublishPreparedError {
    PublishPreparedError::StoreUnavailable(detail.to_owned())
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
    // Every Generation is certified by capturing its machine, and a capture needs the disk.
    if request.disk_mib == Some(0) {
        return Err(PublishPreparedError::InvalidSource(
            "disk_mib must be at least 1: a Generation without a writable disk cannot be captured"
                .to_owned(),
        ));
    }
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
    let shape = requested_shape(request);
    let rootfs_tar_digest = request
        .rootfs_tar_sha256
        .as_deref()
        .map(|digest| {
            OciDigest::parse(digest).map_err(|_| {
                PublishPreparedError::InvalidSource(
                    "rootfs_tar_sha256 must be sha256:<64 lowercase hex digits>".to_owned(),
                )
            })
        })
        .transpose()?;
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
            rootfs_tar_digest: rootfs_tar_digest.as_ref(),
        },
        &host,
    )
    .map_err(|error| map_generation_error(&request.reference, &error))?;

    certify(&paths.capture_bin, &stage.path, compiled.memory_mib)?;
    publish_prepared_bundle(
        root,
        &request.reference,
        expected_id,
        &PreparedBundleSource::Directory(&stage.path),
    )
    .map_err(|error| map_generation_error(&request.reference, &error))
}

/// Captures and certifies the Candidate in `entry` with the tool at `capture_bin`.
///
/// The tool boots a machine on content the request chose and has no jail, so it is given nothing
/// of this service's environment, which may hold its credentials.
pub(super) fn certify(
    capture_bin: &Path,
    entry: &Path,
    memory_mib: u64,
) -> Result<(), PublishPreparedError> {
    let captured = Command::new(capture_bin)
        .arg(entry)
        .arg(memory_mib.to_string())
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| {
            PublishPreparedError::CompileFailed(format!(
                "snapshot certification tool could not be launched: {error}"
            ))
        })?;
    if captured.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&captured.stderr);
    let summary = stderr.lines().last().unwrap_or("capture_snapshot failed");
    Err(PublishPreparedError::CompileFailed(format!(
        "snapshot certification failed: {summary}"
    )))
}

/// The machine shape a compile request asks for, with the defaults an absent field takes.
pub(super) fn requested_shape(request: &PublishPreparedRequest) -> PreparedCompileShape {
    let defaults = PreparedCompileShape::default();
    PreparedCompileShape {
        vcpus: request.vcpus.unwrap_or(defaults.vcpus),
        memory_mib: request.memory_mib.unwrap_or(defaults.memory_mib),
        ceiling_mib: request.ceiling_mib,
        disk_mib: request.disk_mib.unwrap_or(defaults.disk_mib),
        compiler_policy: request.compiler_policy,
        ttl_seconds: request.ttl_seconds.unwrap_or(defaults.ttl_seconds),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compilations_that_meet_on_a_new_store_all_get_a_stage() {
        for _ in 0..100 {
            let store = tempfile::tempdir().expect("store");
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        start.wait();
                        CompileStage::create(store.path()).expect("stage");
                    });
                }
            });
        }
    }
}
