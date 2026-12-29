//! The CPU a machine had when it was read, which a live resize may have moved from its launch.
//!
//! Only the process that holds the machine knows it, and that process writes the members, so it
//! writes this beside them. Memory needs no such note: a machine with added memory is not read.

use std::{fs, io, path::Path};

use soma::MachineShape;

/// The note's name in the staging directory. It is no member, so it is not sealed.
const VCPUS: &str = "vcpus";

/// Writes down how many vCPUs the machine read into `staging` may use.
pub(crate) fn note(staging: &Path, vcpus: u16) -> io::Result<()> {
    fs::write(staging.join(VCPUS), vcpus.to_string())
}

/// The shape a resume launches: the `launched` one with the CPU noted in `staging`.
///
/// A machine host of an earlier build notes none, and its machine is resumed as it was launched.
pub(super) fn at_the_end(staging: &Path, launched: &MachineShape) -> MachineShape {
    fs::read_to_string(staging.join(VCPUS))
        .ok()
        .and_then(|vcpus| vcpus.parse().ok())
        .and_then(|vcpus| {
            MachineShape::new(vcpus, launched.memory_mib(), launched.storage_mib()).ok()
        })
        .map_or_else(
            || launched.clone(),
            |shape| shape.with_capabilities(launched.capabilities().clone()),
        )
}
