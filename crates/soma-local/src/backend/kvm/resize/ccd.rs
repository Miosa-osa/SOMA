//! Broker-enforced single-CCD `cpuset.cpus` pinning for multi-CCD hosts (such as AMD 9950X).
//!
//! `sched_setaffinity` is denied by `soma-jail`'s seccomp filter, so affinity is applied from the
//! broker onto the sandbox's cgroup v2 leaf (`cpuset.cpus`) without relaxing seccomp.
//!
//! Topology is discovered once from `/sys/devices/system/cpu/cpu*/cache/index3/shared_cpu_list`.
//! On dual-CCD hosts (e.g. `0-7,16-23` and `8-15,24-31`, 16 threads per L3 domain), every launched
//! or claimed sandbox whose `booted_vcpus <= domain.thread_count` is assigned round-robin to one
//! CCD. Single-CCD hosts, wider VMs, or `SOMA_CPU_CCD_PIN=off` leave `cpuset.cpus` unset. If
//! `cpuset` is not delegated on the host's cgroup root, `soma-jail` skips `cpuset.cpus` cleanly
//! and never fails launch.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use soma_jail::CgroupLeaf;

/// Environment override (`auto` by default; `off`, `false`, `0`, or `none` disables CCD pinning).
const CCD_PIN_ENV: &str = "SOMA_CPU_CCD_PIN";
/// Linux sysfs CPU topology root.
const SYSFS_CPU_ROOT: &str = "/sys/devices/system/cpu";

/// Operator policy for single-CCD `cpuset.cpus` placement.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum CcdPinMode {
    #[default]
    Auto,
    Off,
}

impl CcdPinMode {
    /// Parses `SOMA_CPU_CCD_PIN` (`auto`/`on`/`true`/`1`/empty -> `Auto`, `off`/`false`/`0`/`none`
    /// -> `Off`).
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "on" | "true" | "1" => Some(Self::Auto),
            "off" | "false" | "0" | "none" => Some(Self::Off),
            _ => None,
        }
    }
}

/// One shared L3 cache domain (CCD) discovered from Linux sysfs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CcdDomain {
    /// Canonical Linux CPU list (e.g. `"0-7,16-23"`).
    pub(crate) cpus: String,
    /// Number of hardware threads in this domain.
    pub(crate) thread_count: u16,
}

fn mode() -> CcdPinMode {
    static MODE: OnceLock<CcdPinMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        std::env::var(CCD_PIN_ENV)
            .ok()
            .and_then(|raw| CcdPinMode::parse(&raw))
            .unwrap_or(CcdPinMode::Auto)
    })
}

fn host_domains() -> &'static [CcdDomain] {
    static DOMAINS: OnceLock<Vec<CcdDomain>> = OnceLock::new();
    DOMAINS.get_or_init(|| {
        let allowed = process_allowed_cpus();
        discover_domains_in(Path::new(SYSFS_CPU_ROOT), allowed.as_deref())
    })
}

/// Picks a single CCD `cpuset.cpus` list for a sandbox of `booted_vcpus`, or `None` when pinning
/// is disabled, the host has at most one L3 domain, or `booted_vcpus` exceeds one CCD's threads.
pub(in crate::backend::kvm) fn select(booted_vcpus: u16) -> Option<String> {
    static NEXT_CCD: AtomicUsize = AtomicUsize::new(0);
    select_from(mode(), host_domains(), &NEXT_CCD, booted_vcpus)
}

/// Best-effort applies single-CCD `cpuset.cpus` to an existing cgroup leaf (such as on primed
/// worker claim). Never fails when `cpuset` is undelegated (`Ok(None)`), and returns a diagnostic
/// string for logging if the kernel refuses an update.
pub(in crate::backend::kvm) fn apply_to_leaf(
    leaf: &CgroupLeaf,
    booted_vcpus: u16,
) -> Result<Option<String>, String> {
    let Some(cpus) = select(booted_vcpus) else {
        return Ok(None);
    };
    leaf.set_cpuset_cpus(&cpus)
        .map_err(|error| format!("cpuset.cpus={cpus} skipped: {error}"))
}

pub(crate) fn select_from(
    pin_mode: CcdPinMode,
    domains: &[CcdDomain],
    counter: &AtomicUsize,
    booted_vcpus: u16,
) -> Option<String> {
    if pin_mode == CcdPinMode::Off || domains.len() <= 1 {
        return None;
    }
    let needed = booted_vcpus.max(1);
    let eligible: Vec<&CcdDomain> = domains
        .iter()
        .filter(|domain| needed <= domain.thread_count)
        .collect();
    if eligible.is_empty() {
        return None;
    }
    let slot = counter.fetch_add(1, Ordering::Relaxed) % eligible.len();
    Some(eligible[slot].cpus.clone())
}

/// Discovers unique shared L3 cache domains under `cpu_root` sorted by lowest CPU index.
///
/// When `allowed_cpus` is present (from `/proc/self/status`), domains that reference CPUs outside
/// the broker's own allowed mask are excluded so nested containers never pin to unreachable CPUs.
pub(crate) fn discover_domains_in(cpu_root: &Path, allowed_cpus: Option<&[u16]>) -> Vec<CcdDomain> {
    let Ok(entries) = fs::read_dir(cpu_root) else {
        return Vec::new();
    };
    let mut by_first: BTreeMap<(u16, String), u16> = BTreeMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(suffix) = name.strip_prefix("cpu") else {
            continue;
        };
        if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let shared_path = entry.path().join("cache/index3/shared_cpu_list");
        let Ok(raw) = fs::read_to_string(shared_path) else {
            continue;
        };
        let list = raw.trim();
        let Some(cpus) = parse_cpu_list(list) else {
            continue;
        };
        if let Some(allowed) = allowed_cpus
            && !cpus.iter().all(|cpu| allowed.binary_search(cpu).is_ok())
        {
            continue;
        }
        let Some(&first) = cpus.first() else {
            continue;
        };
        let Ok(count) = u16::try_from(cpus.len()) else {
            continue;
        };
        by_first.entry((first, list.to_owned())).or_insert(count);
    }
    by_first
        .into_iter()
        .map(|((_, cpus), thread_count)| CcdDomain { cpus, thread_count })
        .collect()
}

fn process_allowed_cpus() -> Option<Vec<u16>> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status
        .lines()
        .find(|line| line.starts_with("Cpus_allowed_list:"))?;
    let list = line.split_once(':')?.1.trim();
    parse_cpu_list(list)
}

/// Expands a Linux cpulist (`"0-7,16-23"`) into a sorted deduplicated vector of CPU indices.
pub(crate) fn parse_cpu_list(raw: &str) -> Option<Vec<u16>> {
    if raw.is_empty() || raw.len() > 128 {
        return None;
    }
    let mut out = Vec::new();
    for part in raw.split(',') {
        if part.is_empty() {
            return None;
        }
        if let Some((start, end)) = part.split_once('-') {
            if !start.bytes().all(|byte| byte.is_ascii_digit())
                || !end.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            let (a, b) = (start.parse::<u16>().ok()?, end.parse::<u16>().ok()?);
            if a > b {
                return None;
            }
            out.extend(a..=b);
        } else {
            if !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            out.push(part.parse::<u16>().ok()?);
        }
    }
    out.sort_unstable();
    out.dedup();
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
#[path = "ccd_tests.rs"]
mod tests;
