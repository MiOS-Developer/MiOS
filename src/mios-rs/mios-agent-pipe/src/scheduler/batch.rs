// AI-hint: Holds requests for the same endpoint and model for a short window so a server without its own batching gets them together.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/batch.py, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs
use futures_util::future::BoxFuture;
use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};

/// An open window. Taking it off the map drops `open`, which lets everyone waiting on it go.
struct Window {
    closes: Instant,
    held: usize,
    open: watch::Sender<()>,
}

/// One hold window per endpoint and model. Endpoints matching a native hint are never held.
pub struct Coalescer {
    interval_s: f64,
    max_size: usize,
    native_hints: Vec<String>,
    windows: Mutex<HashMap<(String, String), Window>>,
}

impl Coalescer {
    pub fn new(interval_s: f64, max_size: i64, native_hints: &[String]) -> Coalescer {
        Coalescer {
            // Decades, so that an endless interval can still be added to the clock.
            interval_s: interval_s.clamp(0.0, 1e9),
            max_size: usize::try_from(max_size).unwrap_or(0).max(1),
            native_hints: native_hints
                .iter()
                .map(|hint| hint.trim().to_owned())
                .filter(|hint| !hint.is_empty())
                .collect(),
            windows: Mutex::default(),
        }
    }

    /// Returns when this key's window is full or its interval has passed. `endpoint` is a `host:port`.
    pub fn hold<'a>(&'a self, endpoint: &'a str, model: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if self.native_hints.iter().any(|hint| endpoint.contains(hint)) {
                return;
            }
            if let Some((mut open, closes)) = self.join(endpoint, model) {
                // Either way the window is over: nothing is ever sent on it.
                let _ = tokio::time::timeout_at(closes, open.changed()).await;
            }
        })
    }

    /// A place in the window and when that closes; None when this request filled it.
    fn join(&self, endpoint: &str, model: &str) -> Option<(watch::Receiver<()>, Instant)> {
        let now = Instant::now();
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        windows.retain(|_, window| window.closes > now);
        let key = (endpoint.to_owned(), model.to_owned());
        let window = windows.entry(key.clone()).or_insert_with(|| Window {
            closes: now + Duration::try_from_secs_f64(self.interval_s).unwrap_or(Duration::ZERO),
            held: 0,
            open: watch::Sender::new(()),
        });
        window.held += 1;
        if window.held >= self.max_size || window.closes <= now {
            windows.remove(&key);
            return None;
        }
        Some((window.open.subscribe(), window.closes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::future::join_all;

    async fn took(work: impl std::future::Future) -> Duration {
        let start = Instant::now();
        work.await;
        start.elapsed()
    }

    /// Long enough that a test which waits for it fails, short enough to wait for.
    const LONG: f64 = 30.0;
    const SHORT: f64 = 0.05;

    fn at_once(took: Duration) -> bool {
        took < Duration::from_secs(10)
    }
    fn waited(took: Duration) -> bool {
        took >= Duration::from_millis(50) && at_once(took)
    }

    #[tokio::test]
    async fn a_window_closes_when_full_or_after_its_interval() {
        let full = Coalescer::new(LONG, 3, &[]);
        for _ in 0..2 {
            let three = join_all((0..3).map(|_| full.hold("remote:9999", "m")));
            assert!(at_once(took(three).await));
        }
        assert!(full.windows.lock().unwrap().is_empty());

        let open = Coalescer::new(SHORT, 2, &[]);
        // Another model or endpoint does not fill the window, and a closed one is not joined again.
        let apart = [("a:1", "m1"), ("a:1", "m2"), ("b:2", "m1")];
        for _ in 0..2 {
            let calls = join_all(apart.map(|(endpoint, model)| open.hold(endpoint, model)));
            assert!(waited(took(calls).await));
        }
    }

    #[tokio::test]
    async fn a_leader_that_gives_up_does_not_strand_the_others() {
        let held = Coalescer::new(SHORT, 8, &[]);
        let leader = tokio::time::timeout(Duration::from_millis(5), held.hold("a:1", "m"));
        let (gone, follower) = tokio::join!(leader, took(held.hold("a:1", "m")));
        assert!(gone.is_err());
        assert!(waited(follower));
    }

    #[tokio::test]
    async fn native_lanes_and_empty_windows_do_not_wait() {
        let native = Coalescer::new(LONG, 8, &[" 8500 ".into(), " ".into()]);
        assert!(at_once(took(native.hold("localhost:8500", "m")).await));
        let other = native.hold("localhost:8501", "m");
        assert!(tokio::time::timeout(Duration::from_millis(20), other)
            .await
            .is_err());
        for (interval, size) in [(0.0, 8), (-1.0, 8), (LONG, 0)] {
            let open = Coalescer::new(interval, size, &[]);
            assert!(at_once(took(open.hold("a:1", "m")).await));
        }
        for interval in [1e18, f64::INFINITY] {
            let open = Coalescer::new(interval, 2, &[]);
            let two = join_all((0..2).map(|_| open.hold("a:1", "m")));
            assert!(at_once(took(two).await));
        }
    }
}
