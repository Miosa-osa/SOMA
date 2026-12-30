//! The packet protocol one jailed VMM worker serves over its control descriptor.
//!
//! A worker inside the jail has no filesystem, no environment, and no argument beyond its
//! descriptor manifest, so its supervisor drives the lifecycle by writing one request packet
//! to the control socket and reading one reply packet back.
//!
//! The packets carry this crate's contract types unchanged: a request decodes into a
//! [`Launch`](crate::Launch), an [`Execute`](crate::Execute), or a [`Stop`](crate::Stop), and
//! a reply is the encoding of the [`Ready`](crate::Ready), [`Executed`](crate::Executed),
//! [`Stopped`](crate::Stopped), or [`Failure`](crate::Failure) the Machine produced.
//! The encoding is one line of ASCII so that a supervisor, a live test, and a log all read the
//! same bytes.

mod error;
mod field;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod files;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod memory;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use files::{
    FILE_CONTROL_CEILING, file_work, read_file_answer, read_file_request, write_file_answer,
    write_file_request,
};
mod outcome;
mod pairing;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod pty;
mod reply;
mod request;
mod window;

pub use error::ControlError;
pub use outcome::Outcome;
pub use pairing::{
    PairingError, WorkerIdentity, build_identity, declare_supervisor_build, supervisor_build,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use pty::PtyRequest;
pub use reply::Reply;
pub use request::{MAX_REQUEST_BYTES, Request};
pub use window::{MAX_OUTPUT_WINDOW_BYTES, MAX_REPLY_BYTES, OutputStream, OutputWindow};

/// The version of this packet protocol.
///
/// No request or reply packet carries it. The worker states it once, with its release and
/// commit, after the attestation in the first packet it sends, and a supervisor asks nothing of
/// a worker that states another; see [`WorkerIdentity`]. The number names the packet layout in
/// `--version` and in the compatibility table of `docs/product/reference/versioning.md`, and it
/// changes whenever a packet's layout does.
///
/// Version 4 is version 3 with three more file requests: a directory listing from a cursor
/// (`ReadDirectoryFrom`), a directory made with a mode and its parents (`MakeDirectoryWith`),
/// and a whole-file replacement (`Replace`), whose bytes travel raw after the request header.
///
/// Version 5 is version 4 with one more request, `capture`, which boots the source machine of a
/// Generation and writes its snapshot into the files that came with it. It also gives a
/// checkpoint request the time its guest may take to write its files, and its answer what the
/// guest did.
pub const CONTROL_PROTOCOL_VERSION: u16 = 5;
