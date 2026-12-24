//! G1 and G2: the boot-log clear before the capture point and the lockdown block.
//!
//! A Generation is captured after boot, so anything the golden boot left in the kernel ring buffer
//! is copied into every restored Instance. Clearing it before the capture keeps the guest's own
//! log empty for the workload that later runs there.
//!
//! The lockdown block narrows the information surface a workload can read about the machine it is
//! sharing: the kernel log and pointer addresses through the `dmesg_restrict`, `kptr_restrict`, and
//! `perf_event_paranoid` sysctls, then the device and procfs files that carry the same facts. None
//! of this is a boundary against root inside the guest; it is what a non-root workload is allowed
//! to learn.
//!
//! `/proc` must stay completely free of child mounts (overmounts). Whenever a process inside an
//! unprivileged user namespace calls `mount("proc", ..., "proc", ...)`, Linux's
//! `fs/namespace.c:mount_too_revealing()` checks `mnt_already_visible()` and rejects the mount
//! with `EPERM` if `/proc` has any child mount over a file or non-empty directory. Bind-mounting
//! over `/proc/version` therefore breaks `bwrap --proc /proc --unshare-all`,
//! `unshare --user --map-root-user --pid --fork --mount-proc`, and rootless container runtimes
//! across every guest. `/proc/version` already carries only the deterministic build identity
//! pinned in `kernel/source.json`, while `chmod 0o000` on `/proc/config.gz` changes only the inode
//! mode and adds no child mount.

#![allow(unsafe_code)]

use std::{fs, io::ErrorKind, os::unix::fs::PermissionsExt as _, path::Path};

use super::write_sysctl;
use crate::contained_read;

/// Files whose read permission is removed outright without mounting over `/proc`.
const HIDDEN: [&str; 2] = ["/dev/kmsg", "/proc/config.gz"];
/// The `SYSLOG_ACTION_CLEAR` request of the kernel's `syslog` syscall.
const SYSLOG_ACTION_CLEAR: libc::c_int = 5;

/// Applies the lockdown sysctls and strips permissions on restricted files.
///
/// # Errors
///
/// Returns a short reason for the first sysctl that could not be applied. The per-file mode change
/// is best effort and never fails the step: root keeps `CAP_DAC_OVERRIDE` regardless, so it
/// narrows what a non-root workload reads and nothing else.
pub(super) fn lockdown() -> Result<(), String> {
    for (name, value) in [
        ("kernel/dmesg_restrict", 1),
        ("kernel/kptr_restrict", 1),
        ("kernel/perf_event_paranoid", 2),
    ] {
        write_sysctl(name, value)?;
    }
    for path in HIDDEN {
        hide_path(Path::new(path));
    }
    Ok(())
}

/// Removes every permission bit on `path` when it exists and is not a symlink.
///
/// Updating the inode mode on `/proc/config.gz` avoids creating a mount under `/proc`, keeping
/// procfs fully visible to `mount_too_revealing()` inside unprivileged user namespaces.
fn hide_path(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && !metadata.file_type().is_symlink()
    {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o000));
    }
}

/// Drops everything the golden boot wrote into the kernel ring buffer.
///
/// Called immediately before the capture point, so no restored Instance carries the boot log.
pub fn clear_boot_log() {
    // SAFETY: the kernel `syslog` syscall with `SYSLOG_ACTION_CLEAR` takes no buffer and only
    // empties the ring buffer; a null pointer and a zero length are its no-argument form.
    unsafe {
        libc::syscall(
            libc::SYS_syslog,
            SYSLOG_ACTION_CLEAR,
            std::ptr::null::<u8>(),
            0,
        );
    }
}

/// Ensures `/etc/hosts` names localhost.
///
/// A machine with no network device raises loopback and writes no hosts file, and an image may not
/// even carry `/etc/hosts`, because a container runtime usually creates it at run time. A workload
/// that resolves `localhost` then finds nothing. Measured 2026-10-08: the large shape, which
/// declares no network device, reported no `localhost` line until this step ran. The step is
/// idempotent and leaves a file that already names localhost alone.
///
/// # Errors
///
/// Returns a short reason if the file could not be written, or is no regular file of a size the
/// agent reads whole.
pub(super) fn ensure_localhost() -> Result<(), String> {
    const HOSTS: &str = "/etc/hosts";
    const MAX_HOSTS_BYTES: u64 = 4 * 1024 * 1024;
    // An image can put anything at the path, and neither reading nor writing it may hold init.
    let existing = match contained_read::regular(Path::new(HOSTS), MAX_HOSTS_BYTES) {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::InvalidInput | ErrorKind::FileTooLarge
            ) =>
        {
            return Err(short("hosts", &error));
        }
        Err(_) => Vec::new(),
    };
    with_localhost(existing).map_or(Ok(()), |text| {
        fs::write(HOSTS, text).map_err(|error| short("hosts", &error))
    })
}

/// The hosts file with a `localhost` line added, or `None` when it has one.
///
/// Every byte the image put there is kept, in whatever encoding its comments are.
fn with_localhost(mut hosts: Vec<u8>) -> Option<Vec<u8>> {
    let named = hosts
        .split(u8::is_ascii_whitespace)
        .any(|word| word == b"localhost");
    if named {
        return None;
    }
    if hosts.last().is_some_and(|byte| *byte != b'\n') {
        hosts.push(b'\n');
    }
    hosts.extend_from_slice(b"127.0.0.1 localhost\n");
    Some(hosts)
}

/// Renders a labelled errno, matching the shape the sysctl writer reports.
fn short(label: &str, error: &std::io::Error) -> String {
    format!("{label}:{}", error.raw_os_error().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hosts_file_that_is_not_utf8_keeps_its_lines_when_localhost_is_added() {
        let image = b"# caf\xe9\n10.0.0.9 db".to_vec();
        let written = with_localhost(image).expect("no localhost yet");
        assert_eq!(written, b"# caf\xe9\n10.0.0.9 db\n127.0.0.1 localhost\n");
        assert_eq!(with_localhost(written), None);
    }

    #[test]
    fn the_clear_request_is_the_kernel_clear_action() {
        // SYSLOG_ACTION_CLEAR is 5 in the kernel's `syslog` interface; a different value clears a
        // different buffer, so the constant is pinned here.
        assert_eq!(SYSLOG_ACTION_CLEAR, 5);
    }

    #[test]
    fn hidden_paths_do_not_include_proc_version() {
        assert_eq!(HIDDEN, ["/dev/kmsg", "/proc/config.gz"]);
        assert!(!HIDDEN.contains(&"/proc/version"));
    }

    #[test]
    fn hide_path_clears_mode_bits_and_skips_missing_or_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");

        let file = dir.path().join("config.gz");
        fs::write(&file, b"config").expect("seed file");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("readable mode");
        hide_path(&file);
        let mode = fs::symlink_metadata(&file)
            .expect("stat file")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o000);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("restore for cleanup");

        let missing = dir.path().join("absent");
        hide_path(&missing);
        assert!(!missing.exists());

        let target = dir.path().join("target");
        fs::write(&target, b"keep").expect("seed target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).expect("readable target");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");
        hide_path(&link);
        let target_mode = fs::symlink_metadata(&target)
            .expect("stat target")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(target_mode, 0o644);
    }
}
