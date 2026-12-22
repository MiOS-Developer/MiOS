// AI-hint: Chooses the first reachable, free inference lane of a chain, with cached health and a cooldown after a failure.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/lanes.py, src/mios-rs/mios-agent-pipe/src/routing/lanes_resolver.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Instant,
};

/// The one heavy lane, whichever engine serves it.
pub const HEAVY: &str = "heavy";

/// One inference endpoint: `url` is the /v1 base without a trailing slash, `model` the name to ask it for.
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    pub id: String,
    pub url: String,
    pub model: String,
}

impl Lane {
    pub fn new(id: impl Into<String>, url: impl Into<String>, model: impl Into<String>) -> Lane {
        Lane {
            id: id.into(),
            url: url.into(),
            model: model.into(),
        }
    }

    /// (url, model)
    pub fn as_tuple(&self) -> (String, String) {
        (self.url.clone(), self.model.clone())
    }
}

/// A yes-or-no question to a lane. A question that fails answers false.
pub type Ask = Box<dyn Fn(Arc<App>, Lane) -> BoxFuture<'static, bool> + Send + Sync>;

/// The reply to `/models` lists this model; a listening unrelated service does not.
pub fn serves_model(status: u16, payload: &Value, model: &str) -> bool {
    status == 200
        && payload["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"].as_str() == Some(model)))
}

#[derive(Default)]
struct Health {
    /// Lane id -> (when it was probed, whether it answered), in seconds since the resolver was made.
    seen: HashMap<String, (f64, bool)>,
    /// Lane id -> until when it is not probed.
    cooldown_until: HashMap<String, f64>,
}

pub struct LaneResolver {
    lanes: Vec<Lane>,
    /// Role -> lane ids, best first; the last one is the always-on floor.
    chains: Vec<(String, Vec<String>)>,
    probe: Ask,
    busy: Option<Ask>,
    ttl: f64,
    cooldown: f64,
    started: Instant,
    health: Mutex<Health>,
}

fn address(url: &str, model: &str) -> (String, String) {
    (url.trim_end_matches('/').to_owned(), model.to_owned())
}

impl LaneResolver {
    /// `ttl` and `cooldown` are seconds.
    pub fn new(
        lanes: Vec<Lane>,
        chains: Vec<(String, Vec<String>)>,
        probe: Ask,
        busy: Option<Ask>,
        ttl: f64,
        cooldown: f64,
    ) -> LaneResolver {
        LaneResolver {
            lanes,
            chains,
            probe,
            busy,
            ttl,
            cooldown,
            started: Instant::now(),
            health: Mutex::default(),
        }
    }

    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn held(&self) -> MutexGuard<'_, Health> {
        self.health.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lanes of the role's chain that exist, best first.
    fn chain(&self, role: &str) -> Vec<&Lane> {
        let ids = |name: &str| {
            self.chains
                .iter()
                .find(|(have, ids)| have == name && !ids.is_empty())
                .map(|(_, ids)| ids)
        };
        ids(role)
            .or_else(|| ids(HEAVY))
            .into_iter()
            .flatten()
            .filter_map(|id| self.lanes.iter().find(|lane| lane.id == *id))
            .collect()
    }

    async fn is_up(&self, app: &Arc<App>, lane: &Lane, refresh: bool) -> bool {
        let now = self.now();
        if !refresh {
            let health = self.held();
            if health
                .cooldown_until
                .get(&lane.id)
                .is_some_and(|until| now < *until)
            {
                return false;
            }
            if let Some((_, ok)) = health
                .seen
                .get(&lane.id)
                .filter(|(at, _)| now - at < self.ttl)
            {
                return *ok;
            }
        }
        let ok = (self.probe)(app.clone(), lane.clone()).await;
        self.record(&lane.id, now, ok);
        ok
    }

    fn record(&self, lane_id: &str, now: f64, ok: bool) {
        let mut health = self.held();
        health.seen.insert(lane_id.to_owned(), (now, ok));
        if ok {
            health.cooldown_until.remove(lane_id);
        } else {
            health
                .cooldown_until
                .insert(lane_id.to_owned(), now + self.cooldown);
        }
    }

    /// The first reachable free lane of the role's chain (an unknown role uses "heavy"), else a busy one, else the
    /// floor. None only when the chain has no lanes.
    pub fn pick<'a>(&'a self, app: &'a Arc<App>, role: &'a str) -> BoxFuture<'a, Option<Lane>> {
        Box::pin(async move {
            let chain = self.chain(role);
            let floor = *chain.last()?;
            let mut busy_one = None;
            for lane in &chain {
                let last = lane.id == floor.id;
                if busy_one.is_some() && last {
                    break;
                }
                if !self.is_up(app, lane, false).await {
                    continue;
                }
                // With a single lane above the floor there is nothing to choose.
                let taken = match &self.busy {
                    Some(busy) if !last && chain.len() > 2 => {
                        busy(app.clone(), (*lane).clone()).await
                    }
                    _ => false,
                };
                if !taken {
                    return Some((*lane).clone());
                }
                busy_one = busy_one.or(Some(*lane));
            }
            Some(busy_one.unwrap_or(floor).clone())
        })
    }

    /// After a failed request: a freshly probed lane whose (url, model) is not among `attempted`, which are marked down.
    pub fn pick_alternative<'a>(
        &'a self,
        app: &'a Arc<App>,
        role: &'a str,
        attempted: &'a [(String, String)],
    ) -> BoxFuture<'a, Option<Lane>> {
        Box::pin(async move {
            let mut seen: Vec<_> = attempted
                .iter()
                .map(|(url, model)| address(url, model))
                .collect();
            for lane in &self.lanes {
                if seen.contains(&address(&lane.url, &lane.model)) {
                    self.mark_down(&lane.id);
                }
            }
            for lane in self.chain(role) {
                let own = address(&lane.url, &lane.model);
                if seen.contains(&own) {
                    continue;
                }
                seen.push(own);
                if self.is_up(app, lane, true).await {
                    return Some(lane.clone());
                }
            }
            None
        })
    }

    /// Put a lane on cooldown, so that the next pick passes it over.
    pub fn mark_down(&self, lane_id: &str) {
        self.record(lane_id, self.now(), false);
    }

    /// `{"lanes", "chains", "health", "cooldown_until"}` for the cluster health report.
    pub fn snapshot(&self) -> Value {
        let health = self.held();
        let lanes: Map<String, Value> = self
            .lanes
            .iter()
            .map(|lane| {
                (
                    lane.id.clone(),
                    json!({"url": lane.url, "model": lane.model}),
                )
            })
            .collect();
        let chains: Map<String, Value> = self
            .chains
            .iter()
            .map(|(role, ids)| (role.clone(), json!(ids)))
            .collect();
        let seen: Map<String, Value> = self
            .lanes
            .iter()
            .filter_map(|lane| Some((lane.id.clone(), json!(health.seen.get(&lane.id)?))))
            .collect();
        let cooldown: Map<String, Value> = self
            .lanes
            .iter()
            .filter_map(|lane| Some((lane.id.clone(), json!(health.cooldown_until.get(&lane.id)?))))
            .collect();
        json!({"lanes": lanes, "chains": chains, "health": seen, "cooldown_until": cooldown})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Set = Arc<Mutex<Vec<&'static str>>>;

    fn lane(id: &str, port: u16, model: &str) -> Lane {
        Lane::new(id, format!("http://localhost:{port}/v1"), model)
    }

    /// Lanes "big", "heavy" and "light"; `up` and `busy` hold ids, `calls` records every probe.
    struct Bench {
        app: Arc<App>,
        resolver: LaneResolver,
        up: Set,
        busy: Set,
        calls: Arc<Mutex<Vec<String>>>,
    }

    fn bench(chain: &[&str], up: &[&'static str]) -> Bench {
        let up: Set = Arc::new(Mutex::new(up.to_vec()));
        let busy: Set = Arc::default();
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let (seen, ready, taken) = (calls.clone(), up.clone(), busy.clone());
        let probe: Ask = Box::new(move |_, lane| {
            seen.lock().unwrap().push(lane.id.clone());
            let ok = ready.lock().unwrap().contains(&lane.id.as_str());
            Box::pin(async move { ok })
        });
        let ask: Ask = Box::new(move |_, lane| {
            let full = taken.lock().unwrap().contains(&lane.id.as_str());
            Box::pin(async move { full })
        });
        let chain: Vec<String> = chain.iter().map(|id| id.to_string()).collect();
        Bench {
            app: App::for_test("", &[]),
            resolver: LaneResolver::new(
                vec![
                    lane("light", 8500, "small"),
                    lane(HEAVY, 8520, "mios-heavy"),
                    lane("big", 8521, "mios-heavy"),
                ],
                vec![("heavy".into(), chain)],
                probe,
                Some(ask),
                30.0,
                60.0,
            ),
            up,
            busy,
            calls,
        }
    }

    impl Bench {
        async fn pick(&self) -> String {
            self.resolver.pick(&self.app, "tool").await.unwrap().id
        }
        async fn other(&self, tried: &[(String, String)]) -> Option<String> {
            let found = self.resolver.pick_alternative(&self.app, "tool", tried);
            found.await.map(|lane| lane.id)
        }
        fn probes(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
        /// Let `seconds` pass.
        fn wait(&self, seconds: f64) {
            let mut health = self.resolver.held();
            health.seen.values_mut().for_each(|row| row.0 -= seconds);
            health
                .cooldown_until
                .values_mut()
                .for_each(|until| *until -= seconds);
        }
    }

    #[tokio::test]
    async fn health_is_kept_and_a_failed_lane_rests() {
        let b = bench(&["heavy", "light"], &["heavy", "light"]);
        assert_eq!(b.pick().await, "heavy");
        b.wait(10.0);
        assert_eq!(b.pick().await, "heavy");
        assert_eq!(b.probes(), 1);
        b.wait(21.0);
        b.up.lock().unwrap().clear();
        assert_eq!(b.pick().await, "light", "the floor answers even when down");
        assert_eq!(b.probes(), 3);
        *b.up.lock().unwrap() = vec!["heavy", "light"];
        b.wait(59.0);
        assert_eq!(b.pick().await, "light");
        assert_eq!(b.probes(), 3);
        b.wait(2.0);
        assert_eq!(b.pick().await, "heavy");
        b.resolver.mark_down("heavy");
        assert_eq!(b.pick().await, "light");
    }

    #[tokio::test]
    async fn a_busy_lane_comes_before_the_floor() {
        let b = bench(&["big", "heavy", "light"], &["big", "heavy", "light"]);
        assert_eq!(b.pick().await, "big");
        *b.busy.lock().unwrap() = vec!["big"];
        assert_eq!(b.pick().await, "heavy");
        *b.busy.lock().unwrap() = vec!["big", "heavy"];
        assert_eq!(b.pick().await, "big");
        assert!(!b.calls.lock().unwrap().contains(&"light".to_string()));

        let b = bench(&["heavy", "light"], &["heavy", "light"]);
        *b.busy.lock().unwrap() = vec!["heavy"];
        assert_eq!(b.pick().await, "heavy", "nothing to choose from");
        let none = bench(&["gone"], &["light"]);
        assert_eq!(none.resolver.pick(&none.app, "tool").await, None);
    }

    #[tokio::test]
    async fn after_a_failure_only_a_ready_untried_lane_is_offered() {
        let b = bench(&["heavy", "light"], &["light"]);
        let first = b.resolver.pick(&b.app, "tool").await.unwrap();
        assert_eq!(first.id, "light");
        *b.up.lock().unwrap() = vec!["heavy", "light"];
        assert_eq!(
            b.other(&[first.as_tuple()]).await.as_deref(),
            Some("heavy"),
            "it is probed although it rests"
        );
        assert_eq!(b.probes(), 3);
        assert_eq!(b.resolver.snapshot()["health"]["light"][1], false);
        let all: Vec<_> = b
            .resolver
            .lanes
            .iter()
            .map(|l| (format!("{}/", l.url), l.model.clone()))
            .collect();
        assert_eq!(b.other(&all).await, None);

        let down = bench(&["heavy", "heavy", "light"], &[]);
        assert_eq!(down.other(&[]).await, None);
        assert_eq!(down.probes(), 2, "an alias is asked once");
    }

    #[test]
    fn a_lane_is_known_by_the_model_it_lists() {
        assert!(serves_model(200, &json!({"data": [{"id": "m"}]}), "m"));
        assert!(!serves_model(503, &json!({"data": [{"id": "m"}]}), "m"));
        for other in [
            json!({"data": []}),
            json!({"data": [{"id": "x"}]}),
            json!({}),
            json!([]),
            json!({"data": ["m"]}),
        ] {
            assert!(!serves_model(200, &other, "m"), "{other}");
        }
    }

    #[tokio::test]
    async fn the_snapshot_names_lanes_chains_and_health() {
        let b = bench(&["heavy", "light"], &["light"]);
        b.pick().await;
        let view = b.resolver.snapshot();
        assert_eq!(
            view["lanes"]["heavy"],
            json!({"url": "http://localhost:8520/v1", "model": "mios-heavy"})
        );
        assert_eq!(view["chains"], json!({"heavy": ["heavy", "light"]}));
        assert_eq!(view["health"]["heavy"][1], false);
        assert_eq!(view["health"]["light"][1], true);
        assert!(view["cooldown_until"]["heavy"].as_f64().unwrap() > 59.0);
        assert_eq!(view["cooldown_until"].as_object().unwrap().len(), 1);
    }
}
