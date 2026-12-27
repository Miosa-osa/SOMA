//! Which HTTP/3 connections have nothing to do.
//!
//! The runner keeps a QUIC connection alive itself, because QUIC's own idle timer does not know that
//! a request is waiting for a silent command. Nothing would then end a connection nobody uses, so
//! the requests on it are counted here.

use std::time::Duration;

use tokio::sync::watch;

/// The requests being served on one connection.
pub(super) struct Requests(watch::Sender<usize>);

/// One request, for as long as it is served.
pub(super) struct Serving(watch::Sender<usize>);

impl Requests {
    pub(super) fn new() -> Self {
        Self(watch::Sender::new(0))
    }

    pub(super) fn begin(&self) -> Serving {
        self.0.send_modify(|serving| *serving += 1);
        Serving(self.0.clone())
    }

    /// Returns once no request was served for `limit`.
    pub(super) async fn none_for(&self, limit: Duration) {
        let mut serving = self.0.subscribe();
        loop {
            // The sender is `self`, so neither wait can fail.
            drop(serving.wait_for(|serving| *serving == 0).await);
            if tokio::time::timeout(limit, serving.changed())
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.send_modify(|serving| *serving -= 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(300);
    const SOONER: Duration = Duration::from_secs(299);

    /// Whether a connection that serves `requests` is found unused `after` this long.
    async fn unused_after(requests: &Requests, after: Duration) -> bool {
        tokio::time::timeout(after, requests.none_for(LIMIT))
            .await
            .is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_connection_without_a_request_for_the_whole_limit_is_unused() {
        let requests = Requests::new();
        assert!(!unused_after(&requests, SOONER).await);
        assert!(unused_after(&requests, LIMIT + Duration::from_secs(1)).await);

        let silent = requests.begin();
        assert!(!unused_after(&requests, LIMIT * 10).await);
        drop(silent);
        assert!(unused_after(&requests, LIMIT + Duration::from_secs(1)).await);

        // One that begins and ends between two looks starts the time again.
        let waiting = requests.none_for(LIMIT);
        let between = async {
            tokio::time::sleep(SOONER).await;
            drop(requests.begin());
            tokio::time::Instant::now()
        };
        let ((), ended) = tokio::join!(waiting, between);
        assert!(ended.elapsed() >= LIMIT);
    }
}
