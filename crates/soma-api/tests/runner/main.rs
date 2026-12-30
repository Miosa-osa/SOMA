//! The public runner end to end: real TLS, HTTP/2, HTTP/1.1, and HTTP/3 on a loopback port,
//! a fake control plane on mTLS serving the key feed and taking the journal, and a fake facade in
//! place of KVM.
//!
//! The certificates under `tests/fixtures/runner` are throwaway test material issued by a test
//! CA whose key was discarded; they authenticate nothing outside these tests.

mod admission;
mod clients;
mod command_left;
mod contract;
mod control_plane;
#[cfg(target_os = "linux")]
mod descriptors;
mod facade;
mod files;
mod forward_unanswered;
mod forwarding;
mod h3_bounds;
mod h3_left;
mod h3_quiet;
mod h3_truncated;
mod lifecycle;
mod renewal;
mod resources;
mod resync;
mod stale;
mod stall;
mod support;
mod tenancy;
mod timing;
#[cfg(unix)]
mod tunnel;
#[cfg(unix)]
mod tunnel_client;
#[cfg(unix)]
mod tunnel_key;
mod upload_behind_command;
mod upload_reset;
