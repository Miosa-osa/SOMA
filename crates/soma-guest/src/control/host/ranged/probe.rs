//! Asking the guest which API level it speaks.

use std::time::{Duration, Instant};

use super::super::super::deadline;
use super::{
    ControlError, FileOutcome, FileRequest, GUEST_API_PROBE_PREFIX, GuestApi, HostControlIo,
    MAX_PROBE_NONCE_BYTES, RepairedHostControl,
};

impl<I: HostControlIo> RepairedHostControl<I> {
    /// Asks the guest which API level it speaks, using a read an older guest cannot mistake.
    ///
    /// The nonce must be fresh per session and alphanumeric. Only an exact `"<level> <nonce>\n"`
    /// answer counts; any other answer, including a plain file read or a failure, means the guest
    /// is [`GuestApi::Legacy`]. A legacy guest only ever sees an ordinary read request.
    ///
    /// # Errors
    ///
    /// Returns a redacted File error after poisoning the transport exactly once.
    pub fn probe_guest_api(self, nonce: &[u8]) -> Result<(Self, GuestApi), ControlError> {
        self.probe_until(nonce, deadline::file())
    }

    /// Asks as [`Self::probe_guest_api`] does, and gives the guest `budget` to answer.
    ///
    /// For a host nobody waits behind, which has no reason to give a slow guest up as early as a
    /// caller's file request would.
    ///
    /// # Errors
    ///
    /// Returns a redacted File error after poisoning the transport exactly once.
    pub fn probe_guest_api_within(
        self,
        nonce: &[u8],
        budget: Duration,
    ) -> Result<(Self, GuestApi), ControlError> {
        self.probe_until(nonce, deadline::after(budget))
    }

    fn probe_until(
        mut self,
        nonce: &[u8],
        deadline: Instant,
    ) -> Result<(Self, GuestApi), ControlError> {
        let usable = !nonce.is_empty()
            && nonce.len() <= MAX_PROBE_NONCE_BYTES
            && nonce.iter().all(u8::is_ascii_alphanumeric);
        if !usable {
            return Ok((self, GuestApi::Legacy));
        }
        let mut path = GUEST_API_PROBE_PREFIX.to_vec();
        path.extend_from_slice(nonce);
        let length = u32::try_from(MAX_PROBE_NONCE_BYTES + 8).unwrap_or(u32::MAX);
        let request = FileRequest::Read {
            path: path.into(),
            offset: 0,
            length,
        };
        let (session, outcome) = self.file_until(request, deadline)?;
        self = session;
        let api = match outcome {
            FileOutcome::Read { bytes, .. } => parse_probe(&bytes, nonce),
            _ => GuestApi::Legacy,
        };
        self.api = Some(api);
        Ok((self, api))
    }

    /// Returns the guest's API level, probing at most once per session.
    ///
    /// `cache` is the session's memory of the answer. When it is empty, `nonce` is called for a
    /// fresh nonce, the probe runs, and the answer is stored; when it is full, nothing is sent.
    /// A host should call this before its first level 2 request and never send one to a guest
    /// whose level lacks [`GuestApi::has_ranged_files`].
    ///
    /// # Errors
    ///
    /// Returns a redacted File error after poisoning the transport exactly once.
    pub fn ensure_guest_api(
        mut self,
        cache: &mut Option<GuestApi>,
        nonce: impl FnOnce() -> Vec<u8>,
    ) -> Result<(Self, GuestApi), ControlError> {
        if let Some(level) = *cache {
            self.api = Some(level);
            return Ok((self, level));
        }
        let (session, level) = self.probe_guest_api(&nonce())?;
        *cache = Some(level);
        Ok((session, level))
    }
}

/// Accepts exactly `"<level> <nonce>\n"` with a one-digit level, and nothing else.
fn parse_probe(bytes: &[u8], nonce: &[u8]) -> GuestApi {
    let [level, b' ', rest @ ..] = bytes else {
        return GuestApi::Legacy;
    };
    let Some(echo) = rest.strip_suffix(b"\n") else {
        return GuestApi::Legacy;
    };
    if echo == nonce && level.is_ascii_digit() {
        GuestApi::Level(level - b'0')
    } else {
        GuestApi::Legacy
    }
}
