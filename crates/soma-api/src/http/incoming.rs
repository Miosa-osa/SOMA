//! The reading half of one connection, held to a deadline rather than to a pause between bytes.

use std::{
    cell::Cell,
    io::{self, Read},
    net::TcpStream,
    time::{Duration, Instant},
};

/// A connection's incoming bytes.
///
/// A socket's own read timeout starts again with every byte, so a client that sends one a minute
/// would keep its thread for as long as it liked. While a deadline is set, each read may only take
/// what is left of it. With none, each read is bounded by [`super::server::CONNECTION_TIMEOUT`]
/// alone, which is what an artifact far larger than any request needs.
#[derive(Debug)]
pub struct Incoming<'a> {
    stream: &'a TcpStream,
    deadline: Cell<Option<Instant>>,
}

impl<'a> Incoming<'a> {
    #[must_use]
    pub const fn new(stream: &'a TcpStream) -> Self {
        Self {
            stream,
            deadline: Cell::new(None),
        }
    }

    #[must_use]
    pub const fn stream(&self) -> &'a TcpStream {
        self.stream
    }

    /// Allows everything read from now on `limit` in total, or no total at all.
    pub fn allow(&self, limit: Option<Duration>) {
        self.deadline
            .set(limit.and_then(|limit| Instant::now().checked_add(limit)));
    }
}

impl Read for Incoming<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let wait = match self.deadline.get() {
            None => super::server::CONNECTION_TIMEOUT,
            Some(deadline) => deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
                .ok_or(io::ErrorKind::TimedOut)?,
        };
        self.stream.set_read_timeout(Some(wait))?;
        let mut stream = self.stream;
        stream.read(buffer)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufReader, Write as _},
        net::{TcpListener, TcpStream},
        thread,
        time::Duration,
    };

    use super::Incoming;
    use crate::http::request::Request;

    #[test]
    fn a_client_that_trickles_its_request_is_refused_when_its_time_is_up() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let mut client = TcpStream::connect(listener.local_addr().expect("address")).expect("dial");
        let (stream, _) = listener.accept().expect("accept");
        // Far more often than the deadline, and never finishing the line.
        thread::spawn(move || {
            while client.write_all(b"G").is_ok() {
                thread::sleep(Duration::from_millis(20));
            }
        });
        let incoming = Incoming::new(&stream);
        incoming.allow(Some(Duration::from_millis(300)));

        let refused = Request::read_head_from(&mut BufReader::new(incoming))
            .expect_err("the request never completes");

        assert_eq!(refused.status(), 408);
    }
}
