//! Running one filesystem tool while other volumes are locked, checked and handed out.

use std::{
    ffi::OsString,
    fs::OpenOptions,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Held while a tool is started, and while the store takes or gives back a volume's lock.
///
/// A child holds a copy of every descriptor of this process until it runs its own program, and a
/// file lock lasts as long as any copy does. Two volumes are checked at the same time, so without
/// this the start of one tool could keep the lock of the other volume after its check ended.
static STARTING: Mutex<()> = Mutex::new(());

/// Waits out a tool that is being started, and keeps others from starting while it is held.
pub(super) fn no_tool_starting() -> MutexGuard<'static, ()> {
    STARTING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs one tool to its end.
pub(super) fn run(mut command: Command) -> std::io::Result<ExitStatus> {
    let mut child = {
        let _starting = no_tool_starting();
        let child = command.spawn()?;
        // What the command still holds for the child goes before another tool can copy it.
        drop(command);
        child
    };
    child.wait()
}

/// Checks `file` with `fsck` under the volume's lock, or answers `None` when that did not run.
pub(super) fn check(fsck: &Path, argv: Vec<OsString>, file: &Path) -> Option<i32> {
    let volume = OpenOptions::new().read(true).write(true).open(file).ok()?;
    volume.try_lock().ok()?;
    // The tool holds the lock as its standard input, which it does not read, so the volume stays
    // locked until the tool is gone, also when this process is not there to wait for it.
    let mut command = Command::new(fsck);
    command
        .args(argv)
        .stdin(Stdio::from(volume.try_clone().ok()?));
    let status = run(command);
    let _none_starting = no_tool_starting();
    drop(volume);
    status.ok()?.code()
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{Ext4, RepairOutcome, VolumeRepair};
    use crate::VolumeId;

    /// The volume is also the script the stand-in for `e2fsck` runs, which leaves a process behind
    /// as a daemon killed during a check leaves the tool.
    #[test]
    fn a_volume_stays_locked_while_its_tool_outlives_this_process() {
        let checked = VolumeId::new([9; 16]).expect("nonzero");
        let directory = tempfile::tempdir().expect("temp dir");
        let file = directory.path().join("volume.img");
        let tools = Ext4::at("/bin/sh", "/bin/sh");
        let try_lock = || std::fs::File::open(&file).expect("open").try_lock();

        std::fs::write(&file, "exec 3<&0\nsleep 5 >/dev/null 2>&1 &\n").expect("write");
        assert_eq!(tools.repair(checked, &file).outcome, RepairOutcome::Clean);
        assert!(matches!(try_lock(), Err(std::fs::TryLockError::WouldBlock)));

        let free = directory.path().join("free.img");
        std::fs::write(&free, "exit 0\n").expect("write");
        assert_eq!(tools.repair(checked, &free).outcome, RepairOutcome::Clean);
        let free = std::fs::File::open(&free).expect("open");
        free.try_lock().expect("a check that ended holds nothing");
    }
}
