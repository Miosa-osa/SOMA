//! The links to one peer that carry no call.

use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http_body_util::Full;
use hyper::client::conn::http2::SendRequest;

pub(super) type Link = SendRequest<Full<Bytes>>;

/// The links to one peer that carry no call.
#[derive(Clone, Default)]
pub(super) struct Idle(Arc<Mutex<Vec<Link>>>);

impl Idle {
    /// The link used last, so the ones a burst opened go unused and the owner closes them.
    pub(super) fn take(&self) -> Option<Link> {
        let mut links = self.lock();
        std::iter::from_fn(|| links.pop()).find(|link| !link.is_closed())
    }

    pub(super) fn put(&self, link: Link) {
        let mut links = self.lock();
        links.retain(|link| !link.is_closed());
        links.push(link);
    }

    pub(super) fn clear(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Link>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
