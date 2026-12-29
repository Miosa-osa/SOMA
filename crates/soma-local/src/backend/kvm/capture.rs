//! Where the source machine of a Generation runs while it is captured.
//!
//! What it boots is the content of an image, which is as hostile here as it is after a launch, so
//! a host that jails its sandboxes jails this machine as well. A host that jails nothing captures
//! in the process of the tool, as it launches in the process of its machine host.

use std::ffi::{OsStr, OsString};

use soma_kvm::x86_64::Hypervisor;
use soma_vmm::Generation;
use soma_vmm::sandbox::{self, SourceDisks, SourceOutputs};

use super::jailed::{self, Anchors};

/// Turns the jail of a capture off on a host that has one.
const SWITCH: &str = "SOMA_CAPTURE_JAIL";

/// Where a capture ran.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapturedIn {
    /// In a worker inside a jail, as a sandbox runs.
    Jail,
    /// In this process, because the host jails nothing or the operator turned it off.
    ThisProcess,
}

/// Boots the source machine of `generation` and writes its snapshot into `outputs`.
///
/// On return the machine is gone and nothing else holds the files. A host whose jail is
/// configured and does not work refuses the capture instead of running it without one.
///
/// # Errors
///
/// Returns why nothing usable was written, for a person to read.
pub fn capture_source(
    generation: &Generation,
    disks: SourceDisks,
    outputs: SourceOutputs,
) -> Result<CapturedIn, String> {
    let place = place(
        Anchors::is_configured(),
        std::env::var_os(SWITCH).as_deref(),
    );
    match place {
        CapturedIn::Jail => jailed::capture::capture(generation, disks, &outputs)?,
        CapturedIn::ThisProcess => {
            sandbox::capture_source(Hypervisor::Device, generation, disks, outputs)?;
        }
    }
    Ok(place)
}

fn place(jail_configured: bool, switch: Option<&OsStr>) -> CapturedIn {
    let off = switch.and_then(OsStr::to_str).is_some_and(|value| {
        ["0", "off", "false"].contains(&value.trim().to_ascii_lowercase().as_str())
    });
    if jail_configured && !off {
        CapturedIn::Jail
    } else {
        CapturedIn::ThisProcess
    }
}

/// The settings [`capture_source`] reads, for a service that starts the capture tool with nothing
/// else of its environment. None of them is a secret.
pub(super) fn settings(read: impl Fn(&str) -> Option<OsString>) -> Vec<(&'static str, OsString)> {
    Anchors::VARIABLES
        .into_iter()
        .chain([SWITCH])
        .filter_map(|name| read(name).map(|value| (name, value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_that_jails_sandboxes_jails_a_capture_unless_the_operator_turns_it_off() {
        let on = |value: Option<&str>| place(true, value.map(OsStr::new));
        for value in [None, Some(""), Some("1"), Some("on"), Some("unheard of")] {
            assert_eq!(on(value), CapturedIn::Jail, "{value:?}");
        }
        for value in ["0", "off", " False "] {
            assert_eq!(on(Some(value)), CapturedIn::ThisProcess, "{value}");
        }
        assert_eq!(place(false, None), CapturedIn::ThisProcess);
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
        assert!(settings(|_| None).is_empty(), "an unset one stays unset");
    }
}
