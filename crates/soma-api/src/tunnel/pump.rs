//! The byte pump behind a tunnel once its `101` is sent, for both faces.
//!
//! Unix only: the guest end is a Unix socket to the process that hosts the machine.

use std::{
    net::{Shutdown, TcpStream},
    os::unix::net::UnixStream,
    pin::pin,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, Interest},
    net::unix::OwnedReadHalf,
    time::{Instant, sleep, timeout},
};

const CHUNK: usize = 16 * 1024;
/// How often a tunnel is asked whether it idled out, may stay open, and still has a guest.
const POLL: Duration = Duration::from_secs(1);
/// How long an ended tunnel waits for each end to take what is left for it, and its close.
const CLOSE_GRACE: Duration = Duration::from_secs(5);
/// How long a tunnel stays open in silence once either end has ended its side. An end that only
/// stopped sending and one that is gone look the same until something is sent to it, and one that
/// is gone would keep the tunnel's place for the whole idle limit.
const HALF_CLOSED: Duration = Duration::from_secs(60);

/// [`pump`] for the loopback face, on the thread that served the connection.
pub fn pump_blocking(client: &TcpStream, guest: &UnixStream, idle: Duration) {
    // A host with no descriptor to give ends this tunnel, and not the service.
    let _ended = run_here(client, guest, idle);
    let _ignored = client.shutdown(Shutdown::Both);
    let _ignored = guest.shutdown(Shutdown::Both);
}

fn run_here(client: &TcpStream, guest: &UnixStream, idle: Duration) -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    client.set_nonblocking(true)?;
    let (client, guest) = (client.try_clone()?, guest.try_clone()?);
    runtime.block_on(async {
        let client = tokio::net::TcpStream::from_std(client)?;
        pump(client, super::into_async(guest)?, idle, || {}, || true).await;
        Ok(())
    })
}

/// When bytes last moved, in milliseconds since the pump started, and whether a side has ended.
struct Clock {
    started: Instant,
    last: AtomicU64,
    half_closed: AtomicBool,
}

impl Clock {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last: AtomicU64::new(0),
            half_closed: AtomicBool::new(false),
        }
    }

    fn mark(&self) {
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last.store(now, Ordering::Release);
    }

    /// One side has ended, and the silence that ends the tunnel is counted from here.
    fn half_close(&self) {
        self.half_closed.store(true, Ordering::Release);
        self.mark();
    }

    fn is_idle(&self, idle: Duration) -> bool {
        let limit = if self.half_closed.load(Ordering::Acquire) {
            idle.min(HALF_CLOSED)
        } else {
            idle
        };
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(now.saturating_sub(self.last.load(Ordering::Acquire))) >= limit
    }
}

/// Which end of a direction failed.
enum Failed {
    Source,
    Sink,
}

/// Pumps bytes between `client` and `guest` until both have ended their side, one is gone, or
/// `idle` passes with no bytes moving, a minute at most once a side has ended. A side that
/// ends still receives what the other sends.
///
/// `touch` is called each time bytes were passed on, so the sandbox's idle timer runs from the
/// last of them: a report left out would let the timer run ahead of the traffic. It must be cheap.
/// `allowed` is asked every second, whether or not bytes move, and the tunnel ends once it answers
/// no.
pub async fn pump<C>(
    client: C,
    guest: tokio::net::UnixStream,
    idle: Duration,
    touch: impl Fn(),
    allowed: impl Fn() -> bool,
) where
    C: AsyncRead + AsyncWrite + Unpin,
{
    let clock = Clock::new();
    let (mut client_read, mut client_write) = tokio::io::split(client);
    let (mut guest_read, mut guest_write) = guest.into_split();
    {
        let mut upstream = pin!(copy(&mut client_read, &mut guest_write, &clock, &touch));
        let mut downstream = Box::pin(copy(&mut guest_read, &mut client_write, &clock, &touch));
        let mut watchdog = pin!(watch(&clock, idle, &allowed));
        let mut sending = true;
        let received = loop {
            tokio::select! {
                received = &mut downstream => break Some(received),
                sent = &mut upstream, if sending => match sent {
                    // The client is gone, so nobody is left to receive.
                    Err(Failed::Source) => break None,
                    Ok(()) | Err(Failed::Sink) => {
                        sending = false;
                        clock.half_close();
                    }
                },
                () = &mut watchdog => break None,
            }
        };
        drop(downstream);
        match received {
            Some(Ok(())) if sending => {
                clock.half_close();
                tokio::select! {
                    _sent = &mut upstream => {}
                    () = &mut watchdog => {}
                    () = left(&guest_read) => {}
                }
            }
            // The client takes nothing more. What it had sent is still the guest's.
            Some(Err(Failed::Sink)) if sending => {
                let _late = timeout(CLOSE_GRACE, &mut upstream).await;
            }
            _ => {}
        }
    }
    // Both ends are closed in order, so the client sees a clean end (a TLS `close_notify`
    // among them) rather than a connection that vanished. One that accepts nothing is not waited
    // for: it would keep the tunnel's place for as long as it liked.
    let _ignored = timeout(CLOSE_GRACE, client_write.shutdown()).await;
    let _ignored = timeout(CLOSE_GRACE, guest_write.shutdown()).await;
}

/// Returns once the tunnel was silent for as long as it may be or may no longer be open.
async fn watch(clock: &Clock, idle: Duration, allowed: &impl Fn() -> bool) {
    loop {
        sleep(POLL).await;
        if clock.is_idle(idle) || !allowed() {
            return;
        }
    }
}

/// Returns once the host has closed its whole end, and not only the side it sends on.
async fn left(guest: &OwnedReadHalf) {
    while let Ok(ready) = guest.ready(Interest::WRITABLE).await {
        if ready.is_write_closed() {
            return;
        }
        sleep(POLL).await;
    }
}

/// Moves bytes until `from` ends, and passes that end on to `to`.
async fn copy<R, W>(
    from: &mut R,
    to: &mut W,
    clock: &Clock,
    touch: &impl Fn(),
) -> Result<(), Failed>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = vec![0_u8; CHUNK];
    loop {
        let read = match from.read(&mut buffer).await {
            Ok(read) => read,
            // How a TLS client that closes without a `close_notify` ends.
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => 0,
            Err(_) => return Err(Failed::Source),
        };
        if read == 0 {
            let _ignored = to.shutdown().await;
            return Ok(());
        }
        let mut rest = &buffer[..read];
        while !rest.is_empty() {
            match to.write(rest).await {
                Ok(written) if written > 0 => rest = &rest[written..],
                _ => return Err(Failed::Sink),
            }
            clock.mark();
        }
        // A TLS end holds what its socket did not take until it is flushed, and the next write
        // may be a request away.
        to.flush().await.map_err(|_| Failed::Sink)?;
        clock.mark();
        touch();
    }
}

#[cfg(test)]
#[path = "pump_tests.rs"]
mod tests;
