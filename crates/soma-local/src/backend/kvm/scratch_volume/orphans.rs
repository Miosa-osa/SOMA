//! Scratch disks whose machine is gone and will never remove them.
//!
//! The end of a machine removes its disk, and so does the next launch of the same Instance. A
//! host that lost power, or whose machine hosts were killed, does neither, and after a reboot its
//! state root may hold no record that names the Instance either. The file is then all that is
//! left of the sandbox, so the start of the service looks at the files themselves.

use std::{
    fs::{File, OpenOptions},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use soma::{InstanceId, SandboxLiveness};

use super::{super::host, directory};

/// How long after its last write a disk nobody holds may belong to a launch that is still
/// making it: another service on the same head root holds no socket this one can see, and a
/// machine takes the lock on its disk only once the disk is complete.
const MAKING: Duration = Duration::from_mins(2);

/// Removes every scratch disk that no machine stands on.
///
/// `hosts` is where the machine hosts of this service are addressed. A disk too young to be
/// judged is looked at once more when it is not.
pub(in crate::backend::kvm) fn sweep(hosts: PathBuf) {
    let disks = directory();
    if remove_orphans(&disks, &hosts, MAKING) == 0 {
        return;
    }
    let again = move || {
        std::thread::sleep(MAKING);
        remove_orphans(&disks, &hosts, MAKING);
    };
    // Without the thread they stay until the next start.
    let _started = std::thread::Builder::new()
        .name("soma-scratch-sweep".to_owned())
        .spawn(again);
}

/// One pass over `disks`. Returns how many were passed over only for their age.
fn remove_orphans(disks: &Path, hosts: &Path, making: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(disks) else {
        return 0;
    };
    let (mut removed, mut young) = (0_usize, 0_usize);
    for path in entries.flatten().map(|entry| entry.path()) {
        match judge(&path, hosts, making) {
            Some(Verdict::Orphan(_locked)) => match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(error) => eprintln!(
                    "soma: the scratch disk {} of a machine that is gone was not removed: {error}",
                    path.display()
                ),
            },
            Some(Verdict::Young) => young += 1,
            None => {}
        }
    }
    if removed > 0 {
        eprintln!("soma: removed {removed} scratch disk(s) of machines that are gone");
    }
    young
}

enum Verdict {
    /// Nothing stands on it. Its lock is held here until it is removed.
    Orphan(File),
    Young,
}

/// What to do with `path`; nothing for a file that is not a scratch disk, or that a machine has.
fn judge(path: &Path, hosts: &Path, making: Duration) -> Option<Verdict> {
    let instance = path.file_name()?.to_str()?.strip_suffix(".img")?;
    let instance = InstanceId::new(instance).ok()?;
    let disk = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !disk.metadata().ok()?.is_file() {
        return None;
    }
    // A machine holds the lock for as long as it runs, also one whose host has died.
    disk.try_lock().ok()?;
    // The host of a machine its guest is restarting keeps the disk while no machine holds it.
    if host::liveness(hosts, &instance) != SandboxLiveness::Absent {
        return None;
    }
    // A write in the future is one from before the clock was set back.
    let written = disk.metadata().ok()?.modified().ok()?;
    if written.elapsed().is_ok_and(|age| age < making) {
        return Some(Verdict::Young);
    }
    Some(Verdict::Orphan(disk))
}

#[cfg(test)]
mod tests {
    use std::{os::unix::net::UnixListener, time::SystemTime};

    use super::*;

    #[test]
    fn only_the_disks_no_machine_stands_on_are_removed() {
        let root = tempfile::tempdir().expect("root");
        let (disks, hosts) = (root.path().join("disks"), root.path().join("hosts"));
        std::fs::create_dir_all(&disks).expect("disks");
        std::fs::create_dir_all(&hosts).expect("hosts");
        let id = |byte: &str| InstanceId::new(byte.repeat(16)).expect("id");
        let long_ago = SystemTime::now() - Duration::from_hours(1);
        let disk = |name: &str, written: SystemTime| {
            let path = disks.join(name);
            let file = File::create(&path).expect("disk");
            file.set_len(1 << 20).expect("sized");
            file.set_modified(written).expect("dated");
            (path, file)
        };
        let of = |byte: &str| format!("{}.img", id(byte).as_str());

        let (gone, _) = disk(&of("a1"), long_ago);
        let (ahead, _) = disk(&of("a2"), SystemTime::now() + Duration::from_hours(1));
        // Its host is dead and its worker is not.
        let (held, machine) = disk(&of("a3"), long_ago);
        machine.try_lock().expect("the machine's lock");
        // Its guest is restarting, so only its host answers for it.
        let (served, _) = disk(&of("a4"), long_ago);
        let _host =
            UnixListener::bind(hosts.join(format!("{}.sock", id("a4").as_str()))).expect("host");
        let (making, _) = disk(&of("a5"), SystemTime::now());
        let (other, _) = disk("notes.img", long_ago);

        assert_eq!(remove_orphans(&disks, &hosts, MAKING), 1, "one is young");

        assert!(!gone.exists() && !ahead.exists());
        for kept in [held, served, making.clone(), other] {
            assert!(kept.exists(), "{}", kept.display());
        }
        remove_orphans(&disks, &hosts, Duration::ZERO);
        assert!(!making.exists(), "it was never a machine's");
        assert_eq!(remove_orphans(&disks.join("none"), &hosts, MAKING), 0);
    }
}
