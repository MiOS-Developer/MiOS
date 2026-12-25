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
    use futures_util::{future::join_all, FutureExt};

    /// Long enough that a test which waits for it fails.
    const LONG: f64 = 30.0;
    const SHORT: f64 = 0.05;

    /// Hold these calls together and check of each whether it waited out `SHORT` or went at once.
    async fn check(label: &str, open: &Coalescer, calls: &[(&str, &str)], waits: bool) {
        let start = Instant::now();
        let took = calls.iter().map(|(endpoint, model)| async {
            open.hold(endpoint, model).await;
            start.elapsed()
        });
        for (took, call) in join_all(took).await.into_iter().zip(calls) {
            assert!(took < Duration::from_secs(10), "{label}: {call:?} {took:?}");
            // A caller may join a window that opened just before `start`.
            let waited = took >= Duration::from_millis(40);
            assert!(waited || !waits, "{label}: {call:?} {took:?}");
        }
    }

    #[tokio::test]
    async fn a_window_closes_when_full_or_after_its_interval() {
        let one = ("remote:9999", "m");
        let apart = [("a:1", "m1"), ("a:1", "m2"), ("b:2", "m1")];
        // Each is called twice: a closed window is not joined again.
        for (label, interval_s, max_size, calls, waits) in [
            ("full", LONG, 3, &[one; 3][..], false),
            ("not full", SHORT, 8, &[one; 4], true),
            ("alone", SHORT, 2, &[one], true),
            ("other models and endpoints", SHORT, 2, &apart, true),
            ("no interval", 0.0, 8, &[one], false),
            ("negative interval", -1.0, 8, &[one], false),
            ("no size", LONG, 0, &[one], false),
            ("huge interval", 1e18, 2, &[one; 2], false),
            ("endless interval", f64::INFINITY, 2, &[one; 2], false),
        ] {
            let open = Coalescer::new(interval_s, max_size, &[]);
            for _ in 0..2 {
                check(label, &open, calls, waits).await;
            }
            // Joining clears the windows whose time is over.
            open.join("last", "m");
            let left = open.windows.lock().unwrap().len();
            assert_eq!(
                left,
                usize::from(interval_s > 0.0 && max_size > 1),
                "{label}"
            );
        }

        let open = Coalescer::new(SHORT, 8, &[]);
        let leader = tokio::time::timeout(Duration::from_millis(5), open.hold("a:1", "m"));
        let followers = check("the leader gave up", &open, &[("a:1", "m"); 2], true);
        let (gone, ()) = tokio::join!(leader, followers);
        assert!(gone.is_err());
    }

    #[tokio::test]
    async fn native_lanes_do_not_wait_and_the_others_share_a_window_by_key() {
        let hints = [" 8442 ", "8441", "8450", " "].map(str::to_owned);
        for (hints, endpoint, at_once) in [
            (&hints[..], "localhost:8442", true),
            (&hints, "localhost:8441", true),
            (&hints, "localhost:8450", true),
            (&hints, "localhost:8501", false),
            (&hints, "api.example.com", false),
            (&[], "localhost:8442", false),
        ] {
            let open = Coalescer::new(LONG, 8, hints);
            let gone = open.hold(endpoint, "m").now_or_never().is_some();
            assert_eq!(gone, at_once, "{endpoint} {hints:?}");
        }

        let open = Coalescer::new(LONG, 3, &[]);
        let calls = [("e", "a"), ("e", "b"), ("f", "a"), ("e", "a")];
        let interval = Duration::from_secs(30);
        let opened = Instant::now() + interval;
        let places = calls.map(|(endpoint, model)| open.join(endpoint, model));
        let latest = Instant::now() + interval;
        for (place, call) in places.iter().zip(calls) {
            let (_, closes) = place
                .as_ref()
                .unwrap_or_else(|| panic!("{call:?} did not wait"));
            assert!(
                opened <= *closes && *closes <= latest,
                "{call:?} {closes:?}"
            );
        }
        let windows = open.windows.lock().unwrap();
        let held = |endpoint: &str, model: &str| windows[&(endpoint.into(), model.into())].held;
        assert_eq!(windows.len(), 3);
        assert_eq!([held("e", "a"), held("e", "b"), held("f", "a")], [2, 1, 1]);
    }
}
