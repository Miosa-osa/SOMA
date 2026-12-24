//! Compiles an OCI image layout or custom rootfs tar archive into a staged prepared Candidate
//! directory ready for host snapshot certification and atomic publication.

use std::{fs, path::Path};

use soma::{MachineShape, OciDigest, OciImage, OciPlatform};

use super::{
    PreparedPublishError, PreparedPublishErrorKind,
    incoming::StagingGuard,
    reference::{ValidatedReference, validate_prepared_reference},
    rootfs_layout::wrap_rootfs_tar,
    shape::{PreparedCompileShape, select_compiler_profile},
    tree::{require_real_dir, verify_err, write_private_file},
    verify_pinned_digest,
};
use crate::{
    ImportLimits, ImportOciLayout, NormalizeOciRootfs, OciSelection, RootfsLimits,
    generation::{
        candidate::CandidateId,
        compile::compile_generation,
        manifest::encode_candidate,
        request::{BuildHost, CompileGeneration, MachineInputs, Toolchain},
        template::{LifetimeLimits, StartupBehavior, TemplateImage, TemplateRevision},
        verify::verify_candidate,
    },
    import_oci_layout, normalize_oci_rootfs,
};

/// Input rootfs source for local Generation compilation.
#[derive(Clone, Copy, Debug)]
pub enum PreparedCompileInput<'a> {
    /// An existing OCI 1.1 image layout directory (`oci-layout`, `index.json`, `blobs/`).
    OciLayout(&'a Path),
    /// A custom rootfs `.tar` or `.tar.gz` archive to wrap into a temporary OCI layout.
    RootfsTar(&'a Path),
}

/// Host build toolchain and pinned guest kernel/agent inputs for local compilation.
#[derive(Clone, Copy, Debug)]
pub struct PreparedCompileHost<'a> {
    pub kernel: &'a Path,
    pub kernel_config: &'a Path,
    pub early_init: &'a Path,
    pub guest_agent: &'a Path,
    pub erofs_tools: &'a Path,
    pub e2fsprogs: &'a Path,
}

/// One local compilation request targeting a private staging directory.
#[derive(Clone, Copy, Debug)]
pub struct PreparedCompileRequest<'a> {
    pub reference: &'a str,
    pub input: PreparedCompileInput<'a>,
    pub shape: PreparedCompileShape,
    /// The SHA-256 the caller expects of the rootfs archive's own bytes, when it states one.
    /// Only a [`PreparedCompileInput::RootfsTar`] source has archive bytes to compare.
    pub rootfs_tar_digest: Option<&'a OciDigest>,
}

/// The verified Candidate staged into `staging_entry`, ready for snapshot capture and promotion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledPreparedCandidate {
    pub reference: String,
    pub candidate_id: CandidateId,
    pub policy_version: u16,
    pub memory_mib: u64,
    pub entry_count: u32,
}

/// Compiles an OCI layout or custom rootfs tar into a verified Candidate directory at
/// `staging_entry` (writing `store/`, `candidate.somacan`, and `reference`).
///
/// The result is a Candidate, not a ready Generation: a KVM host must still boot and certify it
/// (producing `generation.id`) before publishing into a prepared store.
///
/// # Errors
///
/// Returns a typed [`PreparedPublishError`] naming the first validation, import, normalization,
/// compilation, or Candidate verification failure.
pub fn compile_prepared_candidate(
    staging_entry: &Path,
    request: &PreparedCompileRequest<'_>,
    host: &PreparedCompileHost<'_>,
) -> Result<CompiledPreparedCandidate, PreparedPublishError> {
    let validated = validate_prepared_reference(request.reference)?;
    let profile = select_compiler_profile(&request.shape)?;
    require_host_inputs(host)?;
    require_real_dir(staging_entry, "compilation staging directory")?;

    let store = staging_entry.join("store");
    fs::create_dir_all(&store).map_err(|_| compile_err("failed to create staged store"))?;
    let work = StagingGuard::create(staging_entry, ".compile-work")?;

    let generated_layout = work.path().join("oci-layout");
    let layout_path = source_layout(request, &validated, &generated_layout)?;

    let platform = OciPlatform::linux_amd64();
    let imported = import_oci_layout(ImportOciLayout::new(
        layout_path,
        &store,
        OciSelection::Platform(&platform),
        ImportLimits::default(),
    ))
    .map_err(|error| compile_err(&format!("OCI layout import failed: {error}")))?;
    let normalized = normalize_oci_rootfs(NormalizeOciRootfs::new(
        &imported,
        &store,
        RootfsLimits::default(),
    ))
    .map_err(|error| compile_err(&format!("rootfs normalization failed: {error}")))?;

    let workload = normalized.workload();
    require_pin(&validated, workload.manifest_digest())?;
    let image = OciImage::parse(validated.as_str()).map_err(|_| {
        PreparedPublishError::new(
            PreparedPublishErrorKind::InvalidReference,
            "invalid image ref",
        )
    })?;
    let shape = MachineShape::new(
        request.shape.vcpus,
        request.shape.memory_mib,
        request.shape.disk_mib,
    )
    .map_err(|_| source_err("machine shape is outside valid bounds"))?;
    let lifetime = LifetimeLimits::new(request.shape.ttl_seconds)
        .map_err(|_| source_err("ttl_seconds is outside valid bounds"))?;
    let revision = TemplateRevision::new(
        TemplateImage::new(
            image,
            workload.manifest_digest().clone(),
            workload.platform().clone(),
        ),
        shape,
        StartupBehavior::readiness_only(),
        lifetime,
        profile.policy_version,
    )
    .map_err(|_| source_err("template revision could not be constructed for this shape"))?;

    let formatter_staging = work.path().join("fmt");
    fs::create_dir_all(&formatter_staging)
        .map_err(|_| compile_err("failed to create formatter staging dir"))?;
    let build_host = BuildHost::new(
        &formatter_staging,
        Toolchain::new(host.erofs_tools, host.e2fsprogs),
        MachineInputs::new(
            host.kernel,
            host.kernel_config,
            host.early_init,
            host.guest_agent,
        ),
    );
    let compiled = compile_generation(CompileGeneration::new(
        &revision,
        &normalized,
        &store,
        &profile,
        build_host,
    ))
    .map_err(|error| compile_err(&format!("Generation compilation failed: {error}")))?;

    verify_candidate(&store, compiled.id(), &profile)
        .map_err(|_| verify_err("compiled Candidate failed independent verification"))?;
    let candidate_bytes = encode_candidate(&compiled.candidate.manifest)
        .map_err(|_| compile_err("failed to encode compiled Candidate manifest"))?;
    write_private_file(&staging_entry.join("candidate.somacan"), &candidate_bytes)?;
    write_private_file(
        &staging_entry.join("reference"),
        validated.as_str().as_bytes(),
    )?;
    drop(work);

    Ok(CompiledPreparedCandidate {
        reference: validated.as_str().to_owned(),
        candidate_id: compiled.candidate.id,
        policy_version: profile.policy_version,
        memory_mib: request.shape.memory_mib,
        entry_count: normalized.entry_count(),
    })
}

/// The OCI layout to import: the one the request names, or one generated around its archive.
fn source_layout<'a>(
    request: &PreparedCompileRequest<'a>,
    validated: &ValidatedReference,
    generated_layout: &'a Path,
) -> Result<&'a Path, PreparedPublishError> {
    match request.input {
        PreparedCompileInput::OciLayout(path) => {
            if request.rootfs_tar_digest.is_some() {
                return Err(source_err(
                    "a rootfs archive digest applies only to a rootfs archive source",
                ));
            }
            require_real_dir(path, "OCI layout directory")?;
            Ok(path)
        }
        PreparedCompileInput::RootfsTar(tar_path) => {
            fs::create_dir_all(generated_layout)
                .map_err(|_| compile_err("failed to create temporary OCI layout directory"))?;
            let wrapped = wrap_rootfs_tar(tar_path, generated_layout)?;
            // Both are settled by the archive bytes alone, so a wrong archive or a pin over
            // something other than the generated manifest is refused before anything is built.
            if let Some(expected) = request.rootfs_tar_digest
                && expected != &wrapped.archive_digest
            {
                return Err(verify_err(&format!(
                    "the rootfs archive is {} rather than the digest the request states",
                    wrapped.archive_digest.as_str()
                )));
            }
            require_pin(validated, &wrapped.manifest_digest)?;
            Ok(generated_layout)
        }
    }
}

/// Refuses a pin that is not the digest of the OCI manifest being compiled, naming that digest:
/// it is the only pin this source can ever be published under, and the caller cannot read it
/// from anywhere else.
fn require_pin(
    reference: &ValidatedReference,
    manifest_digest: &OciDigest,
) -> Result<(), PreparedPublishError> {
    verify_pinned_digest(reference, manifest_digest).map_err(|_| {
        verify_err(&format!(
            "the pinned reference digest is not the OCI manifest digest {} of this source",
            manifest_digest.as_str()
        ))
    })
}

fn require_host_inputs(host: &PreparedCompileHost<'_>) -> Result<(), PreparedPublishError> {
    for (path, dir, label) in [
        (host.kernel, false, "kernel"),
        (host.kernel_config, false, "kernel configuration"),
        (host.early_init, false, "early init"),
        (host.guest_agent, false, "guest agent"),
        (host.erofs_tools, true, "erofs tools directory"),
        (host.e2fsprogs, true, "e2fsprogs directory"),
    ] {
        let meta =
            fs::metadata(path).map_err(|_| compile_err(&format!("host {label} not found")))?;
        if (dir && !meta.is_dir()) || (!dir && !meta.is_file()) {
            return Err(compile_err(&format!("host {label} has wrong file type")));
        }
    }
    Ok(())
}

fn source_err(detail: &str) -> PreparedPublishError {
    PreparedPublishError::new(PreparedPublishErrorKind::InvalidSource, detail)
}

fn compile_err(detail: &str) -> PreparedPublishError {
    PreparedPublishError::new(PreparedPublishErrorKind::CompileFailed, detail)
}
