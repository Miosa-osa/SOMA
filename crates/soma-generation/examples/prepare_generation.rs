//! Compiles one OCI image into a launchable Generation entry in a prepared store.
//!
//! This is the primitive the server-setup runbook needs and the harness previously kept to
//! itself: it imports an OCI layout, normalizes the rootfs, and runs the Generation compiler with
//! the pinned kernel, its configuration, the static guest agent, and the filesystem tools, then
//! writes one prepared-store entry that the KVM backend can resolve and launch.
//!
//! A prepared-store entry is a directory holding `store/` (the artifact store the compiler wrote),
//! `candidate.somacan` (the exact published Candidate bytes), and `reference` (the image the entry
//! was prepared for). Point the backend at the parent directory with `SOMA_GENERATION_STORE`.
//!
//! The Machine shape comes from the command line here. `prepare_from_template` runs the same
//! pipeline with the shape, lifetime, and network envelope taken from a Template document.
//!
//! `SOMA_PREPARE_VCPUS` and `SOMA_PREPARE_NETWORK` extend the shape past the one the flags
//! describe. A shape above one vCPU or three gigabytes targets compiler profile version 2, and
//! `SOMA_PREPARE_NETWORK=public_internet` declares the network device a Generation must carry
//! for the runner's large shape to put a leased egress bundle behind it. Without it a
//! Generation is built with no network device at all, and no later request can add one.
//!
//! `SOMA_PREPARE_CEILING_MIB` declares the live-resize machine: the most guest memory the
//! Generation can ever have. It targets compiler profile version 3, whose manifest records the
//! hotplug region as the ceiling minus the boot memory, and it must be above the boot memory.
//! Without it the Generation is built with no memory device and cannot be resized in memory.
//!
//! Every Generation declares the durable data volume unless `SOMA_PREPARE_PERSISTENCE=0` says
//! otherwise (SOMA#262): the disk is part of every instance, not a feature of one image. A small
//! machine targets compiler profile version 4; the fixed-memory machines (versions 5 to 8)
//! declare it under their own policy, whose manifest already carries the persistence group.
//! `SOMA_PREPARE_VOLUME_GIB` (10, 20 or 40) names that class; unset, it is the profile's 10 GiB.
//!
//! Usage:
//!
//! ```text
//! prepare_generation <reference> <oci-layout> <kernel> <kernel-config> \
//!     <guest-agent> <erofs-tools> <e2fsprogs> <out-entry> [memory_mib] [storage_mib]
//! ```
//!
//! `SOMA_CAPTURE_WARM`, when set and non-empty, declares the Generation's capture warm plan:
//! commands separated by `;`, each an absolute executable followed by space-separated
//! arguments, for example `/usr/local/bin/node -v`. The plan is carried in the initramfs and
//! is therefore part of the Generation's identity. Unset, the Generation declares none.

use std::error::Error;
use std::path::PathBuf;

use soma::{Capabilities, MachineShape, OciImage};
use soma_generation::{
    CompilerProfile, LifetimeLimits, StartupBehavior, TemplateImage,
    TemplateRevision as CompilerRevision, generation_manifest,
};
use soma_guest::{CaptureWarmPlan, WarmCommand};

#[path = "prepare_generation/args.rs"]
mod args;
#[path = "prepare_generation/build.rs"]
mod build;
#[path = "prepare_generation/publication.rs"]
mod publication;

use args::parse_args;
use build::BuildInputs;

const DEFAULT_MEMORY_MIB: u64 = 1024;
/// The writable size an unstated `storage_mib` builds: the largest class every compiler profile
/// admits, so the default shape (one vCPU, 1024 MiB, profile version 1) can be certified.
const DEFAULT_STORAGE_MIB: u64 = 4096;
const MIB: u64 = 1024 * 1024;
const DEFAULT_TTL_SECONDS: u64 = 3600;
/// The guest RAM above which the shape targets compiler profile version 2.
const V2_MEMORY_MIB: u64 = 3 * 1024;
/// The large fixed disk class selects its own compiler policy.
const LARGE_STORAGE_MIB: u64 = 160 * 1024;

struct Args {
    reference: String,
    inputs: BuildInputs,
    vcpus: u16,
    memory_mib: u64,
    storage_mib: u64,
    network: bool,
    extra_volumes: u8,
}

/// The shape and compiler profile this invocation builds.
///
/// A shape above one vCPU or three gigabytes is the version 2 machine, which is the same rule
/// the compiler's own tests apply, so a Generation built here is the machine its profile names.
/// A ceiling makes it the live-resize machine, and `SOMA_PREPARE_PERSISTENCE` makes it the
/// persistent one, because a Generation that declares a durable volume is not a machine a shape
/// implies: it is a policy a caller has to ask for.
fn shape(args: &Args) -> Result<(MachineShape, CompilerProfile), Box<dyn Error>> {
    let mut shape = MachineShape::new(args.vcpus, args.memory_mib, args.storage_mib)?;
    if args.network {
        shape = shape.with_capabilities(Capabilities::isolated().with_network_access());
    }
    // A ceiling makes this the live-resize machine; the build derives its hotplug region from it.
    let persistence = persistence_requested()?;
    let large_memory = args.memory_mib > soma_kvm::V2_MAX_MEMORY_BYTES / (1024 * 1024);
    let large_storage = args.storage_mib == LARGE_STORAGE_MIB;
    let explicit_profile = match std::env::var("SOMA_PREPARE_COMPILER_POLICY").as_deref() {
        Ok("8") => Some(CompilerProfile::v8()),
        Ok("9") => Some(CompilerProfile::v9()),
        Err(std::env::VarError::NotPresent) => None,
        _ => return Err("SOMA_PREPARE_COMPILER_POLICY must be 8 or 9 when set".into()),
    };
    let profile = if let Some(profile) = explicit_profile {
        if args.inputs.ceiling_mib.is_some() {
            return Err("explicit compiler policy requires fixed memory".into());
        }
        profile
    } else if large_storage || large_memory || args.vcpus > soma_kvm::V2_MAX_VCPUS {
        if args.inputs.ceiling_mib.is_some() {
            return Err("the requested machine uses fixed memory".into());
        }
        if large_storage {
            CompilerProfile::v7()
        } else if large_memory {
            CompilerProfile::v6()
        } else {
            CompilerProfile::v5()
        }
    } else if persistence {
        CompilerProfile::v4()
    } else if args.inputs.ceiling_mib.is_some() {
        CompilerProfile::v3()
    } else if args.vcpus > 1 || args.memory_mib > V2_MEMORY_MIB {
        CompilerProfile::v2()
    } else {
        CompilerProfile::v1()
    };
    // Every instance takes its own disk (SOMA#262): the fixed-memory machines declare the volume
    // under their own policy, whose manifest already carries the persistence group.
    let profile = if persistence && profile.policy_version > 4 {
        profile.with_persistence()
    } else {
        profile
    };
    let profile = with_volume_class(profile, volume_class_requested()?)?;
    let profile = args::with_extra_volumes(profile, args.extra_volumes)?;
    Ok((shape, profile))
}

/// Whether this invocation builds the persistent policy, from `SOMA_PREPARE_PERSISTENCE`.
///
/// It is a setting rather than a shape rule because nothing about a machine implies a durable
/// volume: the caller has to say that this Generation carries one, and the class it carries is
/// the profile's own, so a capture and every launch of it agree without being told again.
pub(crate) fn persistence_requested() -> Result<bool, String> {
    persistence_from(std::env::var("SOMA_PREPARE_PERSISTENCE").as_deref().ok())
}

/// The same reading of one configured value, so the rule is testable without the environment.
pub(crate) fn persistence_from(configured: Option<&str>) -> Result<bool, String> {
    match configured {
        Some("0" | "false") => Ok(false),
        None | Some("" | "1" | "true") => Ok(true),
        Some(other) => Err(format!(
            "SOMA_PREPARE_PERSISTENCE must be 1 or 0, got {other:?}"
        )),
    }
}

/// The volume class a persistent Generation declares, from `SOMA_PREPARE_VOLUME_GIB`.
fn volume_class_requested() -> Result<Option<u32>, String> {
    volume_class_from(std::env::var("SOMA_PREPARE_VOLUME_GIB").as_deref().ok())
}

/// The same reading of one configured value: unset or blank is the profile's own class, and
/// anything but a volume class is refused rather than rounded to one.
pub(crate) fn volume_class_from(configured: Option<&str>) -> Result<Option<u32>, String> {
    match configured {
        None | Some("") => Ok(None),
        Some(value) => match value.parse::<u32>() {
            Ok(gib) if generation_manifest::is_volume_class(gib) => Ok(Some(gib)),
            _ => Err(format!(
                "SOMA_PREPARE_VOLUME_GIB must be one of {:?}, got {value:?}",
                generation_manifest::VOLUME_CLASSES_GIB
            )),
        },
    }
}

/// The profile with its volume at `class`, which only a profile that declares a volume takes.
///
/// The class is the volume device's capacity, so the capture, every restore and every attach of
/// this Generation agree about the file behind the device without being told again.
pub(crate) fn with_volume_class(
    mut profile: CompilerProfile,
    class: Option<u32>,
) -> Result<CompilerProfile, String> {
    match class {
        None => Ok(profile),
        Some(_) if !profile.persistence.enabled => Err(
            "SOMA_PREPARE_VOLUME_GIB names a volume class, but this Generation declares no volume; \
             set SOMA_PREPARE_PERSISTENCE=1"
                .to_owned(),
        ),
        Some(gib) => {
            profile.persistence.size_class_gib = gib;
            Ok(profile)
        }
    }
}

/// The startup behavior, with the capture warm plan `SOMA_CAPTURE_WARM` declares, if any.
fn startup() -> Result<StartupBehavior, Box<dyn Error>> {
    let declared = std::env::var("SOMA_CAPTURE_WARM").unwrap_or_default();
    if declared.is_empty() {
        return Ok(StartupBehavior::readiness_only());
    }
    let commands = declared
        .split(';')
        .map(|command| WarmCommand::parse(command.trim()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(StartupBehavior::readiness_only().with_capture_warm(CaptureWarmPlan::new(commands)?))
}

/// Refuses a writable size the selected profile cannot certify, naming the sizes it can.
///
/// The build narrows its profile to the one class the revision declares, so an inadmissible size
/// compiles and is refused only by certification, after the image was exported and the whole
/// Generation built (SOMA#150). The profile is the table: nothing here lists sizes of its own.
fn admit_storage(profile: &CompilerProfile, args: &Args) -> Result<(), String> {
    if args
        .storage_mib
        .checked_mul(MIB)
        .is_some_and(|bytes| profile.overlay_capacities.contains(&bytes))
    {
        return Ok(());
    }
    let admitted: Vec<String> = profile
        .overlay_capacities
        .iter()
        .map(|bytes| (bytes / MIB).to_string())
        .collect();
    Err(format!(
        "storage_mib {} is not a writable size compiler profile version {} admits for {} vCPU \
         and {} MiB; it admits {} MiB",
        args.storage_mib,
        profile.policy_version,
        args.vcpus,
        args.memory_mib,
        admitted.join(", ")
    ))
}

fn run(args: &Args) -> Result<(), Box<dyn Error>> {
    let startup = startup()?;
    let (shape, profile) = shape(args)?;
    admit_storage(&profile, args)?;
    let policy_version = profile.policy_version;
    let prepared = build::prepare(&args.inputs, profile, |normalized, _store| {
        let workload = normalized.workload();
        Ok(CompilerRevision::new(
            TemplateImage::new(
                OciImage::parse(&args.reference)?,
                workload.manifest_digest().clone(),
                workload.platform().clone(),
            ),
            shape,
            startup.clone(),
            LifetimeLimits::new(DEFAULT_TTL_SECONDS)?,
            policy_version,
        )?)
    })?;
    build::report(&prepared, &args.inputs.out_entry);
    Ok(())
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    // `SOMA_PREPARE_CHECK=1` answers only whether the shape can be built, before any input is
    // read, so a script can refuse a size before it exports an image.
    if std::env::var_os("SOMA_PREPARE_CHECK").is_some_and(|value| !value.is_empty()) {
        if let Err(error) = shape(&args)
            .map_err(|error| error.to_string())
            .and_then(|(_, profile)| admit_storage(&profile, &args))
        {
            eprintln!("prepare refused: {error}");
            std::process::exit(2);
        }
        return;
    }
    if let Err(error) = run(&args) {
        eprintln!("prepare failed: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
#[path = "prepare_generation/tests.rs"]
mod tests;
