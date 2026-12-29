//! Where the source machine of a Generation runs while it is captured.
//!
//! What it boots is the content of an image, which is as hostile here as it is after a launch, so
//! a host that jails its sandboxes jails this machine as well. The settings of that jail are in
//! the environment of the service and not in the shell of whoever runs the tool by hand, so a
//! tool that finds none of them does not take that for a host without a jail: it is told so.

use std::ffi::{OsStr, OsString};

use soma_kvm::x86_64::Hypervisor;
use soma_vmm::Generation;
use soma_vmm::sandbox::{self, SourceDisks, SourceOutputs};

use super::jailed::{self, Anchors};

/// Says that a capture runs without a jail, on a host that has none or in spite of one.
const SWITCH: &str = "SOMA_CAPTURE_JAIL";

/// Where a capture ran.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapturedIn {
    /// In a worker inside a jail, as a sandbox runs.
    Jail,
    /// In this process, because whoever started it said that it needs no jail.
    ThisProcess,
}

/// Where a capture started with this environment runs, to be asked before anything is prepared.
///
/// # Errors
///
/// Returns, for a person to read, that the environment neither describes a jail nor says that
/// none is wanted, or that the jail it describes cannot be used.
pub fn capture_place() -> Result<CapturedIn, String> {
    let place = place(
        Anchors::is_configured(),
        std::env::var_os(SWITCH).as_deref(),
    )?;
    if place == CapturedIn::Jail {
        Anchors::configured().map_err(|error| {
            format!("the jail this host is configured with is unusable: {error:?}")
        })?;
    }
    Ok(place)
}

/// Boots the source machine of `generation` in `place` and writes its snapshot into `outputs`.
///
/// On return the machine is gone and nothing else holds the files. A host whose jail is
/// configured and does not work refuses the capture instead of running it without one.
///
/// # Errors
///
/// Returns why nothing usable was written, for a person to read.
pub fn capture_source(
    place: CapturedIn,
    generation: &Generation,
    disks: SourceDisks,
    outputs: SourceOutputs,
) -> Result<(), String> {
    match place {
        CapturedIn::Jail => jailed::capture::capture(generation, disks, &outputs),
        CapturedIn::ThisProcess => {
            sandbox::capture_source(Hypervisor::Device, generation, disks, outputs)
        }
    }
}

fn place(jail_configured: bool, switch: Option<&OsStr>) -> Result<CapturedIn, String> {
    let off = switch.and_then(OsStr::to_str).is_some_and(|value| {
        ["0", "off", "false"].contains(&value.trim().to_ascii_lowercase().as_str())
    });
    if off {
        Ok(CapturedIn::ThisProcess)
    } else if jail_configured {
        Ok(CapturedIn::Jail)
    } else {
        Err(format!(
            "an image is captured in the jail of its host, and this environment does not \
             describe one: set {} as soma-api has them on this host, or set {SWITCH}=0 on a host \
             that does not jail its sandboxes",
            Anchors::REQUIRED.join(", ")
        ))
    }
}

/// The settings [`capture_source`] reads, for a service that starts the capture tool with nothing
/// else of its environment. None of them is a secret.
///
/// The service launches its sandboxes by the same settings, so where they describe no jail it
/// says for the tool that the host has none, unless the operator stated something else.
pub(super) fn settings(read: impl Fn(&str) -> Option<OsString>) -> Vec<(&'static str, OsString)> {
    let mut settings: Vec<_> = Anchors::VARIABLES
        .into_iter()
        .filter_map(|name| read(name).map(|value| (name, value)))
        .collect();
    let jailed = Anchors::is_configured_by(|name| read(name).is_some());
    let switch = read(SWITCH)
        .filter(|value| !value.is_empty())
        .or_else(|| (!jailed).then(|| "0".into()));
    settings.extend(switch.map(|value| (SWITCH, value)));
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_runs_without_a_jail_only_when_it_is_told_to() {
        let place = |jail, value: Option<&str>| place(jail, value.map(OsStr::new));
        for value in [None, Some(""), Some("1"), Some("on"), Some("unheard of")] {
            assert_eq!(place(true, value), Ok(CapturedIn::Jail), "{value:?}");
            let refused = place(false, value).expect_err("no jail and nothing said of it");
            assert!(refused.contains("SOMA_VMM_BINARY") && refused.contains("SOMA_CAPTURE_JAIL=0"));
        }
        for value in ["0", "off", " False "] {
            for jail in [true, false] {
                assert_eq!(
                    place(jail, Some(value)),
                    Ok(CapturedIn::ThisProcess),
                    "{value}"
                );
            }
        }
    }

    #[test]
    fn the_capture_tool_gets_the_jails_settings_and_no_other() {
        let all = settings(|name| Some(name.into()));
        let names: Vec<_> = all.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                "SOMA_JAIL_CGROUP_ROOT",
                "SOMA_JAIL_ROOT_PARENT",
                "SOMA_VMM_BINARY",
                "SOMA_JAIL_LOG_DIR",
                "SOMA_CAPTURE_JAIL",
            ]
        );
    }

    #[test]
    fn a_service_without_a_jail_says_so_to_the_tool_and_a_jailed_one_does_not() {
        let given = |switch: Option<&str>, jail: bool| {
            settings(|name| match name {
                SWITCH => switch.map(Into::into),
                "SOMA_JAIL_LOG_DIR" => None,
                _ => jail.then(|| name.into()),
            })
            .into_iter()
            .find_map(|(name, value)| (name == SWITCH).then_some(value))
        };
        for unsaid in [None, Some("")] {
            assert_eq!(given(unsaid, false), Some("0".into()));
            assert_eq!(given(unsaid, true), None);
        }
        assert_eq!(given(Some("1"), false), Some("1".into()), "it wants a jail");
    }
}
