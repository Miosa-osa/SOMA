//! Whether the client of a file call or a command still holds its connection.

use std::{io::ErrorKind, net::TcpStream};

use soma::FileCaller;

/// A caller that is gone once its side of `stream` has ended, or `None` when it cannot be watched.
///
/// A client that ended only its sending side reads as gone too. It is asked about only while its
/// call waits for its sandbox's turn, so such a client loses no call that was served at once.
pub(super) fn of(stream: &TcpStream) -> Option<FileCaller> {
    let stream = stream.try_clone().ok()?;
    Some(FileCaller::new(move || has_ended(&stream)))
}

/// The thread that serves the connection asks this while it waits, so nothing else reads or
/// writes the stream while it does not block.
fn has_ended(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let looked = stream.peek(&mut [0]);
    let _restored = stream.set_nonblocking(false);
    match looked {
        Ok(waiting) => waiting == 0,
        Err(error) => !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, net::TcpListener, thread, time::Duration};

    use super::*;

    #[test]
    fn only_a_client_that_ended_its_connection_is_gone() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let mut client = TcpStream::connect(listener.local_addr().expect("address")).expect("dial");
        let (stream, _) = listener.accept().expect("accept");
        let caller = of(&stream).expect("a caller to watch");

        assert!(!caller.is_gone(), "it is waiting for its answer");
        client.write_all(b"G").expect("the next request begins");
        thread::sleep(Duration::from_millis(50));
        assert!(!caller.is_gone(), "it sent its next request early");
        let mut byte = [0];
        std::io::Read::read_exact(&mut &stream, &mut byte).expect("nothing was taken");
        assert_eq!(&byte, b"G");

        drop(client);
        thread::sleep(Duration::from_millis(50));
        assert!(caller.is_gone());
    }
}
