use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use soma_guest::{
    ControlIo, GuestControl, GuestLaunchMaterial, GuestRequest, HostControl, HostControlIo,
    HostLaunchMaterial, LAUNCH_PAGE_SIZE, LaunchNetwork, OperationId, RepairedHostControl,
};

use super::{Response, Step, ask};

/// One end of an in-memory control connection.
pub(in super::super) struct MemoryIo {
    incoming: Receiver<Vec<u8>>,
    outgoing: Sender<Vec<u8>>,
    buffered: VecDeque<u8>,
}

impl ControlIo for MemoryIo {
    type Error = ();

    fn read_exact(&mut self, bytes: &mut [u8], deadline: Instant) -> Result<(), ()> {
        while self.buffered.len() < bytes.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            self.buffered
                .extend(self.incoming.recv_timeout(left).map_err(|_| ())?);
        }
        for byte in bytes {
            *byte = self.buffered.pop_front().ok_or(())?;
        }
        Ok(())
    }

    fn write_all(&mut self, bytes: &[u8], _deadline: Instant) -> Result<(), ()> {
        self.outgoing.send(bytes.to_vec()).map_err(|_| ())
    }

    fn poison(&mut self) {}
}

impl HostControlIo for MemoryIo {
    fn commit_repair(&mut self, _deadline: Instant) -> Result<(), ()> {
        Ok(())
    }

    fn await_input(&mut self, deadline: Instant) -> Result<bool, ()> {
        if self.buffered.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.incoming.recv_timeout(left) {
                Ok(bytes) => self.buffered.extend(bytes),
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(false),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(()),
            }
        }
        Ok(true)
    }
}

fn pair() -> (MemoryIo, MemoryIo) {
    let (host_out, guest_in) = mpsc::channel();
    let (guest_out, host_in) = mpsc::channel();
    let end = |incoming, outgoing| MemoryIo {
        incoming,
        outgoing,
        buffered: VecDeque::new(),
    };
    (end(host_in, host_out), end(guest_in, guest_out))
}

/// A repaired session whose guest takes a shutdown as its very next request and acknowledges it.
pub(in super::super) fn serving_a_shutdown() -> (RepairedHostControl<MemoryIo>, JoinHandle<()>) {
    served_by(|guest| {
        let deadline = Instant::now() + Duration::from_mins(1);
        let (guest, request) = guest.next_request(deadline).expect("a next request");
        assert!(matches!(request, GuestRequest::Shutdown { .. }));
        guest.shutdown_ack(deadline).expect("acknowledged");
    })
}

/// A repaired session whose guest does what `serve` says with every request after the repair.
pub(in super::super) fn served_by(
    serve: impl FnOnce(GuestControl<MemoryIo>) + Send + 'static,
) -> (RepairedHostControl<MemoryIo>, JoinHandle<()>) {
    let network = LaunchNetwork::new(
        3,
        1,
        [0x02, 0, 0, 0, 0, 1],
        [10, 0, 0, 2],
        24,
        [10, 0, 0, 1],
        [10, 0, 0, 1],
        1,
    )
    .expect("network");
    let mut page = [0_u8; LAUNCH_PAGE_SIZE];
    let host = HostLaunchMaterial::generate([0x2c; 32], [1; 16], [2; 16], network)
        .expect("host material")
        .deliver_with(|bytes| {
            page.copy_from_slice(bytes);
            Ok::<(), ()>(())
        })
        .expect("delivery");
    let guest = GuestLaunchMaterial::take_from_page(&mut page)
        .expect("guest material")
        .reseed_with(|_| Ok::<(), ()>(()))
        .expect("entropy");
    let (host_io, guest_io) = pair();
    let deadline = Instant::now() + Duration::from_mins(1);
    let guest = std::thread::spawn(move || {
        let guest = GuestControl::connect(guest, guest_io, deadline).expect("guest session");
        let (guest, _) = guest.next_request(deadline).expect("prepare");
        serve(guest.repair_complete(deadline).expect("repaired"));
    });
    let repaired = HostControl::connect(host, host_io)
        .expect("host session")
        .prepare()
        .expect("repair");
    (repaired, guest)
}

#[test]
fn a_machine_that_was_not_admitted_is_refused_and_its_session_goes_on() {
    // Neither a probe nor a Suspend comes before the shutdown this guest waits for.
    let (repaired, guest) = serving_a_shutdown();
    let (responses, answers) = mpsc::channel();
    let step = ask(
        repaired,
        Err(Response::SuspendRefused),
        &mut None,
        &responses,
    )
    .expect("an answer");

    assert!(matches!(answers.try_recv(), Ok(Response::SuspendRefused)));
    let Step::Refused(repaired) = step else {
        panic!("a machine that was not admitted was suspended");
    };
    repaired
        .shutdown(OperationId::new([7; 16]).expect("operation"))
        .expect("the session still answers");
    guest.join().expect("guest");
}
