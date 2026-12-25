// AI-hint: Subscribers of the /v1/events/ws stream: authentication, per-session filters and bounded delivery of agent events.
// AI-related: usr/lib/mios/agent-pipe/mios_events.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::{
    app::{App, Part},
    info, py, warning,
};

/// Messages a client may fall behind before it is dropped.
const QUEUE: usize = 1000;

/// One connected client's messages. The stream ends when the hub drops a client that is too slow.
pub struct Subscription {
    /// What `unregister` takes.
    pub id: u64,
    pub messages: mpsc::Receiver<String>,
}

struct Subscriber {
    session_id: Option<String>,
    queue: mpsc::Sender<String>,
}

/// server.py's _event_hub.
pub struct AgentEventHub {
    /// Empty when no key is configured, which admits everyone.
    api_key: String,
    /// The next id, and the subscribers by id.
    subscribers: Mutex<(u64, HashMap<u64, Subscriber>)>,
}

impl Part for AgentEventHub {
    fn build(app: &App) -> Self {
        let env = app.env();
        Self {
            api_key: env
                .get("MIOS_AI_KEY")
                .or_else(|| env.get("MIOS_INGRESS_KEY"))
                .cloned()
                .unwrap_or_default(),
            subscribers: Mutex::default(),
        }
    }
}

impl AgentEventHub {
    fn held(&self) -> MutexGuard<'_, (u64, HashMap<u64, Subscriber>)> {
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// `token` is a bare key or a "Bearer" header value.
    pub fn authenticate(&self, token: Option<&str>) -> bool {
        if self.api_key.is_empty() {
            return true;
        }
        let Some(token) = token.filter(|token| !token.is_empty()) else {
            return false;
        };
        let token = token.trim();
        let key = match token.split_at_checked(7) {
            Some((scheme, key)) if scheme.eq_ignore_ascii_case("bearer ") => key.trim(),
            _ => token,
        };
        key == self.api_key
    }

    /// Subscribe a client, optionally to one session's events only.
    pub fn register(&self, session_id: Option<&str>) -> Subscription {
        let (queue, messages) = mpsc::channel(QUEUE);
        let mut held = self.held();
        held.0 += 1;
        let id = held.0;
        let session_id = session_id.map(str::to_owned);
        info!(
            "Registered WebSocket subscriber (session_filter={}, total={})",
            session_id.as_deref().unwrap_or("None"),
            held.1.len() + 1
        );
        held.1.insert(id, Subscriber { session_id, queue });
        Subscription { id, messages }
    }

    pub fn unregister(&self, id: u64) {
        let mut held = self.held();
        held.1.remove(&id);
        info!(
            "Unregistered WebSocket subscriber (remaining={})",
            held.1.len()
        );
    }

    /// Queue an event for every matching subscriber without waiting, dropping those whose queue is
    /// full; returns how many got it.
    pub fn broadcast(&self, event_type: &str, data: &Value, session_id: Option<&str>) -> usize {
        let session_id = session_id.filter(|id| !id.is_empty());
        let message = py::dumps(&json!({
            "jsonrpc": "2.0",
            "method": "agent/event",
            "params": {
                "type": event_type,
                "session_id": session_id.unwrap_or("default"),
                "timestamp": py::now(),
                "data": data,
            },
        }));
        let mut delivered = 0;
        self.held().1.retain(|_, client| {
            let wanted = client.session_id.as_deref().filter(|id| !id.is_empty());
            if wanted.is_some() && session_id.is_some() && wanted != session_id {
                return true;
            }
            let queued = client.queue.try_send(message.clone());
            match &queued {
                Ok(()) => delivered += 1,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    warning!("Subscriber queue full; dropping slow consumer");
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
            queued.is_ok()
        });
        delivered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub(env: &[(&str, &str)]) -> std::sync::Arc<AgentEventHub> {
        App::for_test("", env).part()
    }

    #[test]
    fn a_key_is_asked_for_only_when_one_is_set() {
        let both = &[("MIOS_AI_KEY", "k1"), ("MIOS_INGRESS_KEY", "k2")][..];
        let empty = &[("MIOS_AI_KEY", ""), ("MIOS_INGRESS_KEY", "k2")];
        let good = ["k1", " k1 ", "Bearer k1", "bearer   k1"].map(Some);
        let bad = ["", " ", "k2", "Bearer", "Bearer k", "ééééé"].map(Some);
        for (env, admitted, refused) in [
            (both, &good[..], &[&bad[..], &[None]].concat()[..]),
            (&both[1..], &[Some("k2")], &[Some("k1"), None]),
            (empty, &[None, Some("x")], &[]),
            (&[], &[None, Some("x")], &[]),
        ] {
            let hub = hub(env);
            for (tokens, expected) in [(admitted, true), (refused, false)] {
                for token in tokens {
                    assert_eq!(hub.authenticate(*token), expected, "{env:?} {token:?}");
                }
            }
        }
    }

    #[test]
    fn events_reach_their_session_until_the_queue_is_full() {
        let hub = hub(&[]);
        let mut clients = [None, Some("s1"), Some("s2"), Some("")].map(|id| hub.register(id));
        let data = json!({"text": "é", "step": 3});
        // Who gets it: the client of every session, of s1, of s2, and of the empty name, which is every session too.
        for (kind, session, named, got) in [
            ("token", Some("s1"), "s1", [true, true, false, true]),
            ("thought", Some("s2"), "s2", [true, false, true, true]),
            ("chunk", Some("s3"), "s3", [true, false, false, true]),
            ("chunk", Some(""), "default", [true; 4]),
            ("psi", None, "default", [true; 4]),
        ] {
            let before = py::now();
            let delivered = got.iter().filter(|got| **got).count();
            assert_eq!(
                hub.broadcast(kind, &data, session),
                delivered,
                "{session:?}"
            );
            for (client, got) in clients.iter_mut().zip(got) {
                let text = client.messages.try_recv().ok();
                assert_eq!(text.is_some(), got, "{session:?} to {}", client.id);
                let Some(text) = text else { continue };
                let at = text.strip_prefix(&*format!(
                    r#"{{"jsonrpc": "2.0", "method": "agent/event", "params": {{"type": "{kind}", "session_id": "{named}", "timestamp": "#
                ));
                let at = at
                    .and_then(|at| at.strip_suffix(r#", "data": {"text": "\u00e9", "step": 3}}}"#));
                let at: f64 = at.expect(&text).parse().unwrap();
                assert!((before..=py::now()).contains(&at), "{text}");
            }
        }

        let [mut all, mut one, two, unnamed] = clients;
        hub.unregister(two.id);
        hub.unregister(unnamed.id);
        for _ in 0..QUEUE {
            assert_eq!(hub.broadcast("chunk", &json!({}), Some("s1")), 2);
            all.messages.try_recv().unwrap();
        }
        // The slow client is dropped; what it had queued still arrives, then its stream ends.
        assert_eq!(hub.broadcast("chunk", &json!({}), Some("s1")), 1);
        let left = std::iter::from_fn(|| one.messages.try_recv().ok()).count();
        assert_eq!(left, QUEUE);
        let ended = Err(mpsc::error::TryRecvError::Disconnected);
        assert_eq!(one.messages.try_recv(), ended, "the slow client's stream");
        hub.unregister(all.id);
        assert_eq!(hub.broadcast("chunk", &json!({}), None), 0);

        let _many: Vec<_> = (0..100).map(|_| hub.register(None)).collect();
        assert_eq!(
            hub.broadcast("tool_call", &json!({"tool": "bash"}), None),
            100
        );
    }
}
