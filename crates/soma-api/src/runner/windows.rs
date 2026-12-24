//! The egress windows of the sandboxes this runner created windowed.
//!
//! A windowed sandbox is created with its egress denied and a broker bundle held ready, so a
//! caller can open the public internet for one call and close it again. This is the runner's
//! record of which sandboxes are windowed and which of them has a window open and until when. It
//! is a record of what the runner asked for, not proof of what is in force: the broker's reply to
//! each change is, and a window recorded here is closed when it runs out whether or not the
//! caller comes back.

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use super::ids::SandboxId;

/// The longest a window may stay open. A caller that needs longer opens another.
///
/// It is the ceiling the machine host itself closes a window at, so none is recorded for longer.
pub const MAX_WINDOW: Duration = soma_local::MAX_EGRESS_WINDOW;
/// The longest `window_id` a caller may name.
pub const MAX_WINDOW_ID_BYTES: usize = 64;

/// One open window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Window {
    /// The caller's name for it; the same id asked twice is the same window.
    pub id: String,
    /// Whether the resolvers are reachable while it is open.
    pub dns: bool,
    /// When the runner closes it if the caller has not.
    pub expires: Instant,
    /// The open has been asked of the broker and not yet answered.
    pub opening: bool,
}

impl Window {
    /// Whether it has run out. One still being opened is left to the call that is opening it.
    fn lapsed(&self, now: Instant) -> bool {
        !self.opening && self.expires <= now
    }
}

/// What asking to open a window found.
#[derive(Debug, Eq, PartialEq)]
pub enum Opening {
    /// No window was open; this one is now recorded as opening.
    Fresh,
    /// This window is already open: the same request answers the same way and extends nothing.
    Already(Window),
    /// The same window is still being opened by another call.
    InFlight,
    /// A different window is open.
    Conflict(Window),
    /// The window on record has run out and the host has not been seen to deny it yet. It is
    /// neither open nor shut as far as this record can say, so nothing is opened, and nothing
    /// is answered as open, until the host has been asked to deny and the record is gone.
    Lapsed(Window),
}

#[derive(Debug, Default)]
struct Entry {
    /// What the create named: `denied`, `internet` or `unrestricted`.
    base: Option<&'static str>,
    windowed: bool,
    window: Option<Window>,
    /// Which of this record's creates wrote the entry, or none for one no create has written.
    creation: Option<u64>,
}

/// The windows of one service, by the identity it knows a sandbox by: the runner's sandbox id,
/// or the Instance id on the loopback listener.
#[derive(Debug)]
pub struct Windows<K = SandboxId> {
    inner: Mutex<HashMap<K, Entry>>,
    creations: AtomicU64,
}

impl<K> Default for Windows<K> {
    fn default() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            creations: AtomicU64::new(0),
        }
    }
}

impl<K: Clone + Eq + Hash> Windows<K> {
    fn lock(&self) -> MutexGuard<'_, HashMap<K, Entry>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the network a sandbox was created with, when the create named one.
    ///
    /// A window already recorded for the identity is kept: a create replayed for a sandbox that
    /// is up must not lose the window the service still has to close.
    pub fn created(&self, id: &K, base: &'static str, windowed: bool) {
        let mut windows = self.lock();
        let entry = windows.entry(id.clone()).or_default();
        entry.base = Some(base);
        entry.windowed = windowed;
        entry.creation = Some(self.creations.fetch_add(1, Ordering::Relaxed));
    }

    /// Which create the record of a sandbox is of, for [`Self::forget_creation`].
    #[must_use]
    pub fn creation(&self, id: &K) -> Option<u64> {
        self.lock().get(id).and_then(|entry| entry.creation)
    }

    /// Records that a sandbox may be windowed, while its host has not been asked. An open is then
    /// the host's to answer, and [`Self::base`] stays unknown.
    pub fn maybe_windowed(&self, id: &K) {
        self.lock().entry(id.clone()).or_default().windowed = true;
    }

    /// Records that the host said the sandbox holds no bundle whose rules can change: nothing of
    /// it is open, and one recorded only as [`Self::maybe_windowed`] is not windowed.
    pub fn not_windowed(&self, id: &K) {
        if let Some(entry) = self.lock().get_mut(id) {
            entry.window = None;
            entry.windowed &= entry.base.is_some();
        }
    }

    /// Whether the runner knows this sandbox as windowed, or as one that may be.
    #[must_use]
    pub fn is_windowed(&self, id: &K) -> bool {
        self.lock().get(id).is_some_and(|entry| entry.windowed)
    }

    /// What the create named, when it named one.
    #[must_use]
    pub fn base(&self, id: &K) -> Option<&'static str> {
        self.lock().get(id).and_then(|entry| entry.base)
    }

    /// Marks a window as due now, so the next sweep closes it again. Used when a close was
    /// asked and not confirmed: the window stays recorded until the broker says it is shut.
    pub fn expire_now(&self, id: &K) {
        if let Some(window) = self
            .lock()
            .get_mut(id)
            .and_then(|entry| entry.window.as_mut())
        {
            window.expires = Instant::now();
            window.opening = false;
        }
    }

    /// Marks the window `window_id` as due now when it is the one open on the sandbox, so the
    /// next sweep closes it. Used when a close could not be asked of the host at all. A window
    /// with another id, or one still being opened, is left to the call that owns it.
    pub fn close_owed(&self, id: &K, window_id: &str) {
        if let Some(window) = self
            .lock()
            .get_mut(id)
            .and_then(|entry| entry.window.as_mut())
            .filter(|window| window.id == window_id && !window.opening)
        {
            window.expires = Instant::now();
        }
    }

    /// Records that the host still has to be asked to deny this sandbox: its egress may be open
    /// and the deny that followed was not confirmed. The window on record is made due now; with
    /// none on record, `window_id` is recorded as one, so the sweep has something to close. A
    /// sandbox that has been forgotten is owed nothing.
    pub fn owe(&self, id: &K, window_id: &str) {
        if let Some(entry) = self.lock().get_mut(id) {
            let window = entry.window.get_or_insert_with(|| Window {
                id: window_id.to_owned(),
                dns: false,
                expires: Instant::now(),
                opening: false,
            });
            window.expires = Instant::now();
            window.opening = false;
        }
    }

    /// The window open on a sandbox, if any.
    #[must_use]
    pub fn current(&self, id: &K) -> Option<Window> {
        self.lock().get(id).and_then(|entry| entry.window.clone())
    }

    /// Whether the window on record has run out and is still to be denied: see
    /// [`Opening::Lapsed`].
    #[must_use]
    pub fn lapsed(&self, id: &K) -> bool {
        let now = Instant::now();
        self.lock()
            .get(id)
            .and_then(|entry| entry.window.as_ref())
            .is_some_and(|window| window.lapsed(now))
    }

    /// Records a window as opening, unless one is already there.
    ///
    /// The window is recorded before the broker is asked, so a runner that dies or loses the
    /// answer still has it to close. A window on record that has run out is not answered as
    /// open, whatever its id: the same request repeated after the expiry would otherwise be
    /// told `200` for a window the sweep is about to shut, without the host being asked.
    pub fn begin_open(&self, id: &K, wanted: Window) -> Opening {
        let now = Instant::now();
        let mut windows = self.lock();
        let entry = windows.entry(id.clone()).or_default();
        match &entry.window {
            Some(open) if open.lapsed(now) => Opening::Lapsed(open.clone()),
            Some(open) if open.id == wanted.id && open.opening => Opening::InFlight,
            Some(open) if open.id == wanted.id => Opening::Already(open.clone()),
            Some(open) => Opening::Conflict(open.clone()),
            None => {
                entry.window = Some(Window {
                    opening: true,
                    ..wanted
                });
                Opening::Fresh
            }
        }
    }

    /// The broker confirmed the window; it is open until it expires.
    pub fn opened(&self, id: &K, window_id: &str) {
        if let Some(window) = self
            .lock()
            .get_mut(id)
            .and_then(|entry| entry.window.as_mut())
            .filter(|window| window.id == window_id)
        {
            window.opening = false;
        }
    }

    /// Forgets the window on a sandbox, whatever its id: egress is denied again.
    pub fn closed(&self, id: &K) {
        if let Some(entry) = self.lock().get_mut(id) {
            entry.window = None;
        }
    }

    /// Forgets a sandbox that no longer exists.
    pub fn forget(&self, id: &K) {
        self.lock().remove(id);
    }

    /// Forgets a sandbox that no longer exists, unless a create has written its record since
    /// `creation` was read: that record is another sandbox's.
    pub fn forget_creation(&self, id: &K, creation: Option<u64>) {
        let mut windows = self.lock();
        if windows
            .get(id)
            .is_some_and(|entry| entry.creation == creation)
        {
            windows.remove(id);
        }
    }

    /// Every sandbox the runner holds a record for, windowed or not.
    #[must_use]
    pub fn known(&self) -> Vec<K> {
        self.lock().keys().cloned().collect()
    }

    /// The sandboxes whose window has run out (or never finished opening), to be closed.
    #[must_use]
    pub fn expired(&self, now: Instant) -> Vec<K> {
        self.lock()
            .iter()
            .filter(|(_, entry)| {
                entry
                    .window
                    .as_ref()
                    .is_some_and(|window| window.expires <= now)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// Whether `id` is a name a caller may give a window: short, printable, and free of anything a
/// log line or a path would have to escape.
#[must_use]
pub fn valid_window_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_WINDOW_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests;
