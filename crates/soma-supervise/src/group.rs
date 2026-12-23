//! Process-group containment for one external tool.
//!
//! Every tool is started as the leader of a fresh process group, so one signal reaches the
//! tool and every descendant it forked rather than only the direct child.
//! Signalling a group and observing a leader without reaping it have no safe standard-library
//! equivalent, so this module owns the crate's only `unsafe` calls; nothing else here may
//! signal a process.
//! On platforms without process groups the shims are inert, which is correct because the
//! privileged Linux tools these callers run cannot run there at all.

#![allow(unsafe_code)]

use std::process::{Child, Command};

/// Reserved group identifiers that are never signalled.
const LOWEST_SIGNALLABLE_GROUP: u32 = 2;

/// One tool's process group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Group(u32);

/// Which signal one termination step sends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Signal {
    /// The polite request a well-behaved tool honors.
    Terminate,
    /// The signal a tool cannot catch, block, or ignore.
    Force,
}

/// What one non-reaping look at the group leader found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Leader {
    /// The leader has not exited.
    Running,
    /// The leader exited and is still an unreaped zombie, so its identifier stays reserved.
    Exited(Option<i32>),
    /// The leader cannot be observed, so nothing proves the identifier is still reserved.
    Unknown,
}

impl Group {
    /// The group identifier a freshly spawned isolated child leads.
    ///
    /// [`isolate`] makes the child a group leader, so the group identifier equals its process
    /// identifier.
    pub(crate) const fn new(child_id: u32) -> Self {
        Self(child_id)
    }

    /// Sends one signal to every member of the group.
    ///
    /// The caller must not signal after it has reaped the leader and every other member has
    /// exited, because the identifier is only reserved while the group still has a member.
    #[cfg(unix)]
    pub(crate) fn signal(self, signal: Signal) {
        if self.0 < LOWEST_SIGNALLABLE_GROUP {
            return;
        }
        let Ok(group) = i32::try_from(self.0) else {
            return;
        };
        let number = match signal {
            Signal::Terminate => libc::SIGTERM,
            Signal::Force => libc::SIGKILL,
        };
        // SAFETY: `kill` has no memory preconditions. The negative identifier selects one
        // process group, which is above the reserved identifiers and was created by `isolate`
        // for this invocation, so the call can only reach the tool and its descendants.
        unsafe { libc::kill(-group, number) };
    }

    #[cfg(not(unix))]
    pub(crate) fn signal(self, _signal: Signal) {
        let _ = (self.0, LOWEST_SIGNALLABLE_GROUP);
    }

    /// Looks at the leader without reaping it.
    ///
    /// An exited leader stays a zombie until the caller reaps `child`, and a zombie keeps both
    /// its process identifier and the group identifier reserved, so [`Leader::Exited`] is the
    /// state in which [`Group::signal`] can only reach this group.
    #[cfg(unix)]
    pub(crate) fn leader(self, _child: &mut Child) -> Leader {
        loop {
            // SAFETY: `siginfo_t` is plain data for which all-zero bytes are a valid value.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: `info` is a live, exclusively borrowed `siginfo_t` the kernel may fill, and
            // `WNOWAIT` leaves the child waitable, so the owning `Child` still reaps it.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    libc::id_t::from(self.0),
                    &raw mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if result != 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Leader::Unknown;
            }
            // A reported state change always carries `SIGCHLD` as its signal number, while a
            // child with nothing to report leaves the zeroed structure untouched. The process
            // identifier is not asked, because not every kernel fills it in for a waited child.
            if info.si_signo != libc::SIGCHLD {
                return Leader::Running;
            }
            // SAFETY: `waitid` reported a child state change, which is the `SIGCHLD` layout
            // this accessor reads.
            let status = unsafe { info.si_status() };
            return Leader::Exited((info.si_code == libc::CLD_EXITED).then_some(status));
        }
    }

    #[cfg(not(unix))]
    pub(crate) fn leader(self, child: &mut Child) -> Leader {
        match child.try_wait() {
            Ok(None) => Leader::Running,
            Ok(Some(status)) => Leader::Exited(status.code()),
            Err(_) => Leader::Unknown,
        }
    }
}

/// Starts the tool as the leader of a fresh process group.
#[cfg(unix)]
pub(crate) fn isolate(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
}

#[cfg(not(unix))]
pub(crate) fn isolate(_command: &mut Command) {}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::Leader;
    use super::{Group, Signal};

    #[test]
    fn reserved_group_identifiers_are_never_signalled() {
        Group::new(0).signal(Signal::Terminate);
        Group::new(1).signal(Signal::Force);
        assert_eq!(Group::new(7), Group::new(7));
        assert_ne!(Group::new(7), Group::new(8));
    }

    /// A leader that is signalled after it exits must still hold its identifier.
    #[cfg(unix)]
    #[test]
    fn an_exited_leader_is_observed_without_being_reaped() {
        let mut child = std::process::Command::new("true").spawn().expect("spawn");
        let group = Group::new(child.id());
        let exited = loop {
            match group.leader(&mut child) {
                Leader::Running => std::thread::sleep(std::time::Duration::from_millis(2)),
                other => break other,
            }
        };
        assert_eq!(exited, Leader::Exited(Some(0)));
        // Still a zombie: a second look sees it again and the owner can still reap it.
        assert_eq!(group.leader(&mut child), Leader::Exited(Some(0)));
        assert_eq!(child.wait().expect("reap").code(), Some(0));
        assert_eq!(group.leader(&mut child), Leader::Unknown);
    }
}
