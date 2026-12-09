//! Mapping a captured memory image into a machine's guest RAM, and the diagnostic that makes
//! it resident first.
//!
//! The mapping is private and never copied, so a hundred Instances of one Generation share one
//! set of page-cache pages and each pays only for the pages its own guest writes.
//!
//! Whether the guest finds that memory resident or faults it in a page at a time separates two
//! candidate explanations of where a resume spends its time, and only trying both on one host
//! tells them apart. The walk is linear in the whole image and costs hundreds of milliseconds
//! on a large one, so it is never a default: an operator sets the variable, measures, unsets
//! it. Nothing about the mapping's guarantees changes when they do, because the walk only
//! reads: every page stays shared, and a guest write still takes its own private copy.

use std::fs::File;

use super::{GuestLayout, GuestRam, RamMapping, SnapshotError};
use crate::snapshot::memory::{MappingError, PrivateMapping, ResidentMapping};
use crate::x86_64::error::MachineError;
use crate::x86_64::sandbox::{Milestone, Timeline};

/// Names the diagnostic. Never set on a host serving requests.
const PREFAULT_MEMORY: &str = "SOMA_KVM_PREFAULT_MEMORY";

/// Maps the certified memory object into guest RAM.
///
/// When `huge_pages` is false (the default), the file is mapped `MAP_PRIVATE` so instances share
/// page-cache pages with copy-on-write isolation. When `huge_pages` is true, guest RAM is allocated
/// anonymously with `MADV_HUGEPAGE` and populated sparsely via `SEEK_DATA`/`SEEK_HOLE` so Linux
/// backs compute workloads with 2 MiB transparent hugepages.
///
/// # Errors
///
/// Returns the typed failure of mapping or laying out the memory object.
pub(super) fn map(
    memory: &File,
    size: u64,
    huge_pages: bool,
    timeline: &mut Timeline,
) -> Result<GuestRam, SnapshotError> {
    let layout = GuestLayout::new(size).map_err(MachineError::from)?;
    let (base, len) = if huge_pages {
        ResidentMapping::map(memory, size)?.into_raw()
    } else {
        let mapping = PrivateMapping::map(memory, size)?;
        if std::env::var_os(PREFAULT_MEMORY).is_some() {
            let _ignored = mapping.prefault();
            timeline.mark(Milestone::PrefaultMemory);
        }
        mapping.into_raw()
    };
    let base =
        std::ptr::NonNull::new(base).ok_or(SnapshotError::Mapping(MappingError::ZeroLength))?;
    // The machine now owns the range and unmaps it exactly once, after the VM is released.
    let ram = GuestRam::from_mapping(RamMapping::adopt(base, len), layout)?;
    Ok(ram)
}
