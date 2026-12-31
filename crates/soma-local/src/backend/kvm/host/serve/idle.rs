//! Ending a host whose machine nobody addresses any more.
//!
//! The end is asked for over the host's own socket rather than by reaching into the machine from
//! another thread, so the release still happens on the one thread that owns it. The request waits
//! behind whatever that thread is serving, so the thread decides again when it reads it.

use std::{
    io::ErrorKind,
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use super::super::{CONTROL_TURN, channel, wire::Call};
use crate::backend::kvm::lifecycle::Force;

/// How long a host whose machine nobody is addressing stays alive.
///
/// A client that died between launch and destroy would otherwise leave a machine running for as
/// long as this host does, which is forever. The ceiling is generous enough that an idle agent
/// session is not cut off, and finite enough that an abandoned machine is not a permanent leak. A
/// request can last longer than this, so one is stamped again when it ends, before the loop reads
/// a shutdown that was asked for meanwhile.
const CEILING: Duration = Duration::from_mins(30);
/// How long the guest of a machine that ends here has to write what it holds and leave.
///
/// It is not trusted to be quick, or to answer at all. A destroy that arrives meanwhile waits for
/// its turn, which comes before it gives up.
const LAST_WRITES_WITHIN: Duration = Duration::from_secs(90);
const _: () = assert!(LAST_WRITES_WITHIN.as_secs() + 20 < CONTROL_TURN.as_secs());
/// The release of a machine whose host leaves without having been asked for it.
pub(super) const LAST_WRITES: Force = Force::AfterLastWrites(LAST_WRITES_WITHIN);
/// How often the idle check runs.
const TICK: Duration = Duration::from_secs(15);

/// Notes that the machine is in use now.
pub(in crate::backend::kvm::host) fn stamp(activity: &AtomicU64, started: Instant) {
    activity.store(started.elapsed().as_secs(), Ordering::Relaxed);
}

/// The same, for a request that [`is_use`] may have said is none.
pub(super) fn stamp_use(used: bool, activity: &AtomicU64, started: Instant) {
    if used {
        stamp(activity, started);
    }
}

/// Whether `call` is a use of the machine, which its idle ceiling counts from.
///
/// A resize that asks for nothing only reads the machine's size, and one of the automatic sizing
/// is asked by nobody. Counted, either kept a machine nobody uses for as long as it had a range.
pub(super) fn is_use(call: &Call) -> bool {
    !matches!(
        call,
        Call::Resize { request, automatic, .. }
            if *automatic || *request == crate::ResizeRequest::default()
    )
}

/// How many seconds ago the machine was last used.
pub(super) fn idle_secs(activity: &AtomicU64, started: Instant) -> u64 {
    let last = activity.load(Ordering::Relaxed);
    started.elapsed().as_secs().saturating_sub(last)
}

/// Whether a host whose machine has been idle for `idle_secs` ends now.
///
/// Never for a machine launched with `keep_alive` (ADR 0090): its caller ends it with a stop or
/// a destroy, so a shutdown request on its socket is answered by carrying on.
pub(super) const fn ends(keep_alive: bool, idle_secs: u64) -> bool {
    !keep_alive && idle_secs >= CEILING.as_secs()
}

/// Asks the serve loop to end once the machine is idle, for as long as this host runs, and says
/// whether anything now watches it.
///
/// A machine launched with `keep_alive` is its caller's to end, so nothing is started for it.
///
/// A host whose socket name was removed can no longer be asked by anyone, this watcher included,
/// so `listener`, a second handle to the same socket, is shut down instead: the loop's accept then
/// fails, and it releases the machine on its way out.
pub(super) fn watch(
    keep_alive: bool,
    socket: PathBuf,
    listener: Option<UnixListener>,
    activity: Arc<AtomicU64>,
    started: Instant,
) -> bool {
    !keep_alive && watch_every(socket, listener, activity, started, (CEILING, TICK))
}

/// The same for a machine not asked to stay, with the ceiling and how often it is compared.
fn watch_every(
    socket: PathBuf,
    listener: Option<UnixListener>,
    activity: Arc<AtomicU64>,
    started: Instant,
    (ceiling, tick): (Duration, Duration),
) -> bool {
    thread::Builder::new()
        .name("soma-machine-idle".to_owned())
        .spawn(move || {
            loop {
                thread::sleep(tick);
                if idle_secs(&activity, started) < ceiling.as_secs() {
                    continue;
                }
                match UnixStream::connect(&socket) {
                    Ok(mut stream) => {
                        let _ignored = channel::write_line(&mut stream, &Call::Shutdown);
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionRefused
                        ) =>
                    {
                        if let Some(listener) = listener {
                            // The standard library offers `shutdown` only on a stream; it is the
                            // same call on any socket.
                            let _ignored =
                                UnixStream::from(OwnedFd::from(listener)).shutdown(Shutdown::Both);
                        }
                        return;
                    }
                    // This process could not connect just now, which the next tick may.
                    Err(_) => {}
                }
            }
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_machine_not_asked_to_stay_ends_at_the_idle_ceiling() {
        let ceiling = CEILING.as_secs();
        assert!(!ends(false, ceiling - 1));
        assert!(ends(false, ceiling));
        assert!(!ends(true, ceiling));
        assert!(!ends(true, u64::MAX));
    }

    #[test]
    fn reading_a_size_and_sizing_by_itself_are_no_use_of_a_machine() {
        let resize = |memory_mb, automatic| Call::Resize {
            instance_id: soma::InstanceId::new("a".repeat(32)).expect("instance"),
            request: crate::ResizeRequest {
                cpu_count: None,
                memory_mb,
            },
            automatic,
        };
        assert!(!is_use(&resize(None, false)));
        assert!(!is_use(&resize(None, true)));
        assert!(!is_use(&resize(Some(4_096), true)));
        assert!(is_use(&resize(Some(4_096), false)));

        // What an earlier build sends is a caller's.
        let mut line = serde_json::to_value(resize(Some(4_096), false)).expect("encodes");
        assert!(line["resize"].get("automatic").is_none(), "{line}");
        assert!(is_use(
            &serde_json::from_value(line.take()).expect("decodes")
        ));
    }

    #[test]
    fn a_machine_asked_to_stay_is_given_no_idle_watch() {
        let watched = |keep_alive| {
            let activity = Arc::new(AtomicU64::new(0));
            // No socket is behind this name; a watch that starts first sleeps a whole tick.
            let socket = PathBuf::from("soma-idle-watch-test.sock");
            watch(keep_alive, socket, None, activity, Instant::now())
        };
        assert!(!watched(true));
        assert!(watched(false));
    }

    #[test]
    fn the_watch_of_an_idle_machine_asks_its_host_to_shut_down() {
        let directory = tempfile::tempdir().expect("directory");
        let socket = directory.path().join("host.sock");
        let listener = UnixListener::bind(&socket).expect("the host binds its name");
        let activity = Arc::new(AtomicU64::new(0));
        let often = (Duration::ZERO, Duration::from_millis(10));

        assert!(watch_every(socket, None, activity, Instant::now(), often));

        let (stream, _) = listener.accept().expect("the watch connects");
        let call = channel::hear(&stream, Duration::from_secs(10), 1024);
        assert!(matches!(call, Some(Call::Shutdown)));
    }
}
