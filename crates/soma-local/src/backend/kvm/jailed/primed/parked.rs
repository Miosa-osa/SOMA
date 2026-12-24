//! The wait of a machine host between preparing a jailed worker and being given its launch.

use std::os::fd::{AsFd as _, BorrowedFd};

use rustix::{
    event::{PollFd, PollFlags, poll},
    io::Errno,
};

use super::PrimedJailed;

impl PrimedJailed {
    /// Waits until `launches` has something to read or is closed, and answers `false` when the
    /// parked worker ended first.
    ///
    /// A parked worker was asked for nothing, so whatever its control socket reports is its end.
    pub(in crate::backend::kvm) fn waits_for(&self, launches: BorrowedFd<'_>) -> bool {
        let Ok(control) = self.control() else {
            return false;
        };
        let mut either = [
            PollFd::from_borrowed_fd(launches, PollFlags::IN),
            PollFd::from_borrowed_fd(control.as_fd(), PollFlags::IN),
        ];
        loop {
            match poll(&mut either, None) {
                Ok(_) => return !either[0].revents().is_empty(),
                Err(Errno::INTR) => {}
                Err(_) => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, os::unix::net::UnixStream, thread};

    use soma_jail::ControlSocket;
    use soma_vmm::control::Reply;

    use super::super::tests::{
        first_packet, prepare_socket, recv_packet, test_generation, valid_report,
    };
    use super::*;

    /// A machine host waits for its launch in this call, and leaves when it answers `false`.
    #[test]
    fn a_parked_worker_that_dies_ends_the_wait_for_a_launch() {
        let (supervisor, far) = ControlSocket::pair().expect("pair");
        let (die, dies) = std::sync::mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            let socket = ControlSocket::adopt(far);
            socket.send(&first_packet(&valid_report())).expect("attest");
            let _ = recv_packet(&socket);
            socket.send(&Reply::Prepared.encode()).expect("prepared");
            dies.recv().expect("told to die");
        });
        let primed = prepare_socket(supervisor, test_generation(None), "soma-prewarm-dies")
            .expect("prepared");

        let (mut pool, launches) = UnixStream::pair().expect("the pool's channel");
        pool.write_all(b"{}\n").expect("a launch");
        assert!(primed.waits_for(launches.as_fd()), "the worker still lives");

        let (_pool, launches) = UnixStream::pair().expect("the pool's channel");
        die.send(()).expect("the worker waits");
        assert!(!primed.waits_for(launches.as_fd()));
        worker.join().expect("worker finishes");
    }
}
