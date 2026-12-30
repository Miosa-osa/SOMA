//! Read the command line into the build this example runs.

use soma_generation::{CompilerProfile, generation_manifest::MAX_EXTRA_VOLUME_SLOTS};

use super::{Args, BuildInputs, DEFAULT_MEMORY_MIB, DEFAULT_STORAGE_MIB, PathBuf, build};

pub(super) fn parse_args() -> Result<Args, String> {
    let mut positional = Vec::new();
    let mut cli_extra_volumes: Option<u8> = None;
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--extra-volumes" {
            let value = iter
                .next()
                .ok_or_else(|| "--extra-volumes requires a value in 0..=4".to_owned())?;
            cli_extra_volumes = Some(parse_extra_volumes(&value, "--extra-volumes")?);
        } else if let Some(value) = arg.strip_prefix("--extra-volumes=") {
            cli_extra_volumes = Some(parse_extra_volumes(value, "--extra-volumes")?);
        } else {
            positional.push(arg);
        }
    }
    if positional.len() < 8 || positional.len() > 10 {
        return Err(format!(
            "expected 8 to 10 positional arguments, got {}\n\
             usage: prepare_generation [--extra-volumes <0..=4>] <reference> <oci-layout> \
             <kernel> <kernel-config> <guest-agent> <erofs-tools> <e2fsprogs> <out-entry> \
             [memory_mib] [storage_mib]",
            positional.len()
        ));
    }
    let number = |value: &str, name: &str| {
        value
            .parse::<u64>()
            .map_err(|_| format!("{name} must be a positive integer, got {value:?}"))
    };
    let vcpus = std::env::var("SOMA_PREPARE_VCPUS").map_or(Ok(1_u16), |value| {
        value
            .parse::<u16>()
            .map_err(|_| format!("SOMA_PREPARE_VCPUS must be a positive integer, got {value:?}"))
    })?;
    if vcpus == 0 {
        return Err("SOMA_PREPARE_VCPUS must be at least one".to_owned());
    }
    let network = match std::env::var("SOMA_PREPARE_NETWORK").as_deref() {
        Err(_) | Ok("" | "isolated") => false,
        Ok("public_internet") => true,
        Ok(other) => {
            return Err(format!(
                "SOMA_PREPARE_NETWORK must be isolated or public_internet, got {other:?}"
            ));
        }
    };
    let extra_volumes = match cli_extra_volumes {
        Some(count) => count,
        None => extra_volumes_from(std::env::var("SOMA_PREPARE_EXTRA_VOLUMES").as_deref().ok())?,
    };
    let ceiling_mib = build::ceiling_from_environment()?;
    Ok(Args {
        reference: positional[0].clone(),
        inputs: BuildInputs {
            layout: PathBuf::from(&positional[1]),
            kernel: PathBuf::from(&positional[2]),
            kernel_config: PathBuf::from(&positional[3]),
            agent: PathBuf::from(&positional[4]),
            erofs_tools: PathBuf::from(&positional[5]),
            e2fsprogs: PathBuf::from(&positional[6]),
            out_entry: PathBuf::from(&positional[7]),
            ceiling_mib,
        },
        memory_mib: positional
            .get(8)
            .map_or(Ok(DEFAULT_MEMORY_MIB), |v| number(v, "memory_mib"))?,
        storage_mib: positional
            .get(9)
            .map_or(Ok(DEFAULT_STORAGE_MIB), |v| number(v, "storage_mib"))?,
        vcpus,
        network,
        extra_volumes,
    })
}

pub(crate) fn extra_volumes_from(configured: Option<&str>) -> Result<u8, String> {
    match configured {
        None | Some("") => Ok(0),
        Some(value) => parse_extra_volumes(value, "SOMA_PREPARE_EXTRA_VOLUMES"),
    }
}

fn parse_extra_volumes(value: &str, name: &str) -> Result<u8, String> {
    match value.parse::<u8>() {
        Ok(count) if count <= MAX_EXTRA_VOLUME_SLOTS => Ok(count),
        _ => Err(format!(
            "{name} must be an integer in 0..={MAX_EXTRA_VOLUME_SLOTS}, got {value:?}"
        )),
    }
}

pub(crate) fn with_extra_volumes(
    profile: CompilerProfile,
    extra_volumes: u8,
) -> Result<CompilerProfile, String> {
    if extra_volumes == 0 {
        return Ok(profile);
    }
    if profile.policy_version < 4 || !profile.persistence.enabled {
        return Err(
            "extra volume slots require a persistent Generation (policy >= 4 with \
             SOMA_PREPARE_PERSISTENCE=1)"
                .to_owned(),
        );
    }
    Ok(profile.with_extra_volume_slots(extra_volumes))
}
