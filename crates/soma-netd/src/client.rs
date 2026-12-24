//! The unprivileged client end of the broker's control socket.
//!
//! The broker holds `CAP_NET_ADMIN`; a launcher does not, and must never need it. So a launcher
//! speaks this bounded protocol instead of opening a [`crate::Broker`] in process: one request
//! frame, one reply frame, and for an accepted claim one extra packet carrying the TAP
//! descriptor with `SCM_RIGHTS` and its typed header.
//!
//! An assignment belongs to the kernel-authenticated peer that claimed it. The peer can open
//! another connection to use the assignment after the original connection goes idle.

#![allow(unsafe_code)]
// Socket ABI values are fixed-width by definition; these casts convert `libc` constants and the
// return of `recvmsg`, whose range is bounded by the buffer passed to it.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::cast_ptr_alignment
)]

use std::{
    mem,
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
    path::Path,
    ptr,
    time::Duration,
};

use crate::{
    BundleId, CleanupGeneration, InstanceId, MAX_FRAME, MAX_HEADER, Reply, Request, TransferHeader,
};

mod dial;
mod egress;
pub use egress::EgressState;

/// Why one broker exchange did not produce an answer the caller can use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientError {
    /// No broker this process may reach is listening at the given path.
    Unreachable,
    /// The exchange was truncated, malformed, self-contradictory, not answered in time, or could
    /// not be begun because this process or its host had no descriptor or memory left.
    ///
    /// The broker may still perform a request it did not answer.
    Protocol,
    /// The broker answered with a typed failure code from [`crate::error_code`].
    Refused(u16),
}

/// One authenticated connection to the broker.
#[derive(Debug)]
pub struct BrokerClient {
    socket: OwnedFd,
}

impl BrokerClient {
    /// Connects to the broker socket at `path`, giving the broker a minute for each step.
    ///
    /// # Errors
    ///
    /// As [`Self::connect_within`].
    pub fn connect(path: &Path) -> Result<Self, ClientError> {
        Self::connect_within(path, dial::EXCHANGE)
    }

    /// Connects to the broker socket at `path`, waiting at most `patience` for the connection and
    /// then for each packet sent or received on it.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Unreachable`] when no broker is listening there, which is the only
    /// condition a caller may read as "this host has no network broker", and
    /// [`ClientError::Protocol`] when one is and does not take the connection in time, or when
    /// this process has no descriptor or memory left to ask with.
    pub fn connect_within(path: &Path, patience: Duration) -> Result<Self, ClientError> {
        dial::dial(path, patience).map(|socket| Self { socket })
    }

    /// Sends one request and returns its reply, with any descriptor the broker transferred.
    ///
    /// A transferred TAP arrives non-blocking: a VMM device thread reads it inline, so a
    /// blocking descriptor would stall every other device behind one absent frame, and leaving
    /// that to each caller would make the stall a matter of who remembered. A descriptor this
    /// process had no room for is lost, and the reply then comes without one: the assignment is
    /// the caller's, and only the reply names it.
    ///
    /// An exchange that did not complete ends the connection, so an answer that arrives late is
    /// never read as the answer to the next request, and the broker sees that nobody waits.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Protocol`] for a truncated or self-contradictory exchange and
    /// [`ClientError::Refused`] carrying the broker's own failure code.
    pub fn call(&self, request: &Request) -> Result<(Reply, Option<OwnedFd>), ClientError> {
        let answer = self.exchange(request);
        if matches!(answer, Err(ClientError::Protocol)) {
            // SAFETY: `shutdown` takes no pointer argument, and the descriptor is open.
            unsafe { libc::shutdown(self.socket.as_raw_fd(), libc::SHUT_RDWR) };
        }
        answer
    }

    fn exchange(&self, request: &Request) -> Result<(Reply, Option<OwnedFd>), ClientError> {
        let frame = request.encode();
        // SAFETY: `frame` is a valid buffer for its full length; `MSG_NOSIGNAL` keeps a closed
        // broker from raising `SIGPIPE` in the caller's process.
        let sent = unsafe {
            libc::send(
                self.socket.as_raw_fd(),
                frame.as_ptr().cast(),
                frame.len(),
                libc::MSG_NOSIGNAL,
            )
        };
        if usize::try_from(sent) != Ok(frame.len()) {
            return Err(ClientError::Protocol);
        }
        // A claim the broker accepted arrives as the descriptor packet first and the reply
        // second; every other outcome, a refused claim included, is the reply alone. So the
        // first packet is classified by whether it carried a descriptor rather than by what was
        // asked for, and a refusal is never mistaken for a transfer.
        let (payload, carried) = self.receive()?;
        let (payload, descriptor) = match carried {
            Carried::Nothing => (payload, None),
            carried => {
                let header = TransferHeader::decode(&payload).map_err(|_| ClientError::Protocol)?;
                let (reply, stray) = self.receive()?;
                if !matches!(stray, Carried::Nothing) {
                    return Err(ClientError::Protocol);
                }
                names_the_same_assignment(&reply, &header)?;
                match carried {
                    Carried::One(descriptor) => {
                        set_nonblocking(&descriptor, true)?;
                        (reply, Some(descriptor))
                    }
                    _ => (reply, None),
                }
            }
        };
        match Reply::decode(&payload).map_err(|_| ClientError::Protocol)? {
            Reply::Failed(code) => Err(ClientError::Refused(code)),
            reply => Ok((reply, descriptor)),
        }
    }

    /// Asks the broker to connect to `port` on the guest of an activated bundle this peer
    /// claimed, and returns the connected socket.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Refused`] with the broker's code for a bundle that is not the
    /// caller's, an Instance that does not match, a port outside the allowlist, or a guest that
    /// does not answer, and [`ClientError::Protocol`] for a reply without a socket.
    pub fn connect_guest(
        &self,
        instance: InstanceId,
        bundle: BundleId,
        generation: CleanupGeneration,
        port: u16,
    ) -> Result<OwnedFd, ClientError> {
        let request = Request::Connect {
            instance,
            bundle,
            generation,
            port,
        };
        match self.call(&request)? {
            (Reply::Connected { .. }, Some(socket)) => {
                // Every transferred descriptor arrives non-blocking for the TAP's sake, but this
                // one is a stream its caller pumps with blocking reads on threads of its own; a
                // non-blocking read there answers "nothing yet" as an error, and the tunnel was
                // torn down milliseconds after it opened (#176).
                set_nonblocking(&socket, false)?;
                Ok(socket)
            }
            _ => Err(ClientError::Protocol),
        }
    }

    /// Receives one packet, and the single descriptor it may carry.
    fn receive(&self) -> Result<(Vec<u8>, Carried), ClientError> {
        let mut payload = [0_u8; MAX_FRAME + MAX_HEADER + 1];
        let mut control = [0_u8; 128];
        let mut iov = libc::iovec {
            iov_base: payload.as_mut_ptr().cast(),
            iov_len: payload.len(),
        };
        // SAFETY: `msghdr` is a plain C aggregate for which all-zero bytes are valid.
        let mut message: libc::msghdr = unsafe { mem::zeroed() };
        message.msg_iov = &raw mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = control.len();
        // SAFETY: every pointer inside `message` references live locals sized as declared.
        let received = unsafe {
            libc::recvmsg(
                self.socket.as_raw_fd(),
                &raw mut message,
                libc::MSG_CMSG_CLOEXEC,
            )
        };
        if received <= 0 {
            return Err(ClientError::Protocol);
        }
        let mut descriptors = collect(&message);
        let lost = message.msg_flags & libc::MSG_CTRUNC != 0;
        if message.msg_flags & libc::MSG_TRUNC != 0 || (descriptors.len() > 1 && !lost) {
            return Err(ClientError::Protocol);
        }
        // The kernel cuts the control message short when this process can hold no more
        // descriptors. Whatever it did deliver is closed rather than trusted.
        let carried = if lost {
            Carried::Lost
        } else {
            descriptors.pop().map_or(Carried::Nothing, Carried::One)
        };
        Ok((payload[..received as usize].to_vec(), carried))
    }
}

/// What came with one packet.
enum Carried {
    Nothing,
    One(OwnedFd),
    /// A descriptor was sent and this process could not take it.
    Lost,
}

/// Requires the claim reply to name the exact assignment the descriptor packet named.
fn names_the_same_assignment(reply: &[u8], header: &TransferHeader) -> Result<(), ClientError> {
    match Reply::decode(reply).map_err(|_| ClientError::Protocol)? {
        Reply::Claimed {
            bundle, generation, ..
        }
        | Reply::Connected { bundle, generation }
            if bundle == header.bundle && generation == header.generation =>
        {
            Ok(())
        }
        Reply::Failed(code) => Err(ClientError::Refused(code)),
        // A descriptor that arrived under one assignment and a reply describing another cannot
        // both be true, and taking either would attach a frame path to the wrong lease.
        _ => Err(ClientError::Protocol),
    }
}

/// Collects every descriptor the packet carried, so none is left open on a rejected packet.
fn collect(message: &libc::msghdr) -> Vec<OwnedFd> {
    let mut owned = Vec::new();
    // SAFETY: `CMSG_FIRSTHDR` and `CMSG_NXTHDR` walk only inside the control buffer bounded by
    // `msg_controllen`, and each descriptor read stays within the header's declared length.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(message);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(cmsg);
                let bytes = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                for index in 0..bytes / mem::size_of::<libc::c_int>() {
                    let raw = ptr::read_unaligned(data.cast::<libc::c_int>().add(index));
                    owned.push(OwnedFd::from_raw_fd(raw));
                }
            }
            cmsg = libc::CMSG_NXTHDR(message, cmsg);
        }
    }
    owned
}

/// Puts the transferred descriptor in non-blocking mode.
fn set_nonblocking(descriptor: &OwnedFd, on: bool) -> Result<(), ClientError> {
    let fd = descriptor.as_raw_fd();
    // SAFETY: `fcntl` with these two commands takes no pointer argument.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(ClientError::Protocol);
    }
    let wanted = if on {
        flags | libc::O_NONBLOCK
    } else {
        flags & !libc::O_NONBLOCK
    };
    // SAFETY: as above; `wanted` is the kernel's own flags with only `O_NONBLOCK` changed.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, wanted) } < 0 {
        return Err(ClientError::Protocol);
    }
    Ok(())
}

#[cfg(test)]
#[path = "client/tests.rs"]
mod tests;
