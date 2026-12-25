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

    /// What happens before a lane is asked for.
    enum Do {
        Wait(f64),
        Up(&'static [&'static str]),
        Busy(&'static [&'static str]),
        MarkDown(&'static str),
    }
    use Do::{Busy, MarkDown, Up, Wait};

    /// Lanes "light", "heavy" and "big", and "alias" with the heavy lane's address; `calls` records every probe.
    struct Bench {
        app: Arc<App>,
        resolver: LaneResolver,
        up: Set,
        busy: Set,
        calls: Arc<Mutex<Vec<String>>>,
    }

    fn bench(chain: &[&str]) -> Bench {
        let (up, busy): (Set, Set) = Default::default();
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
        let lanes = [
            ("light", "http://localhost:8500/v1", "small"),
            (HEAVY, "http://localhost:8520/v1", "mios-heavy"),
            ("alias", "http://localhost:8520/v1/", "mios-heavy"),
            ("big", "http://localhost:8521/v1", "mios-heavy"),
        ];
        let lanes = lanes.map(|(id, url, model)| Lane::new(id, url, model));
        let chain = chain.iter().map(|id| id.to_string()).collect();
        let chains = vec![("heavy".into(), chain)];
        Bench {
            app: App::for_test("", &[]),
            resolver: LaneResolver::new(lanes.into(), chains, probe, Some(ask), 30.0, 60.0),
            up,
            busy,
            calls,
        }
    }

    impl Bench {
        fn make(&self, happens: &[Do]) {
            for change in happens {
                match change {
                    Up(ids) => *self.up.lock().unwrap() = ids.to_vec(),
                    Busy(ids) => *self.busy.lock().unwrap() = ids.to_vec(),
                    MarkDown(id) => self.resolver.mark_down(id),
                    Wait(seconds) => {
                        let mut health = self.resolver.held();
                        health.seen.values_mut().for_each(|row| row.0 -= seconds);
                        let rests = health.cooldown_until.values_mut();
                        rests.for_each(|until| *until -= seconds);
                    }
                }
            }
        }
        /// The lane that is picked ("" for none) and the lanes that were probed for it.
        async fn pick(&self) -> (String, Vec<String>) {
            // No chain has this role, so "heavy" answers.
            let lane = self.resolver.pick(&self.app, "tool").await;
            self.seen(lane)
        }
        async fn other(&self, tried: &[(String, String)]) -> (String, Vec<String>) {
            let found = self.resolver.pick_alternative(&self.app, "tool", tried);
            self.seen(found.await)
        }
        fn seen(&self, lane: Option<Lane>) -> (String, Vec<String>) {
            let probed = std::mem::take(&mut *self.calls.lock().unwrap());
            (lane.map_or(String::new(), |lane| lane.id), probed)
        }
    }

    fn want(id: &str, probed: &[&str]) -> (String, Vec<String>) {
        (id.into(), probed.iter().map(|id| id.to_string()).collect())
    }

    /// (what happens, the lane then picked, the lanes probed for it)
    type Step = (&'static [Do], &'static str, &'static [&'static str]);

    #[tokio::test]
    async fn a_lane_is_picked_by_its_health_and_load() {
        const BOTH: &[&str] = &["heavy", "light"];
        const ALL: &[&str] = &["big", "heavy", "light"];
        let picks: [(&str, &[&str], &[Step]); 9] = [
            (
                "health is kept for its time, and a failed lane rests",
                BOTH,
                &[
                    (&[Up(BOTH)], "heavy", &["heavy"]),
                    (&[Wait(10.0)], "heavy", &[]),
                    (&[Wait(21.0), Up(&[])], "light", BOTH),
                    (&[Up(BOTH), Wait(59.0)], "light", &[]),
                    (&[Wait(2.0)], "heavy", &["heavy"]),
                    (&[MarkDown("heavy")], "light", &["light"]),
                ],
            ),
            (
                "old health is asked again",
                BOTH,
                &[
                    (&[Up(BOTH)], "heavy", &["heavy"]),
                    (&[Wait(50.0)], "heavy", &["heavy"]),
                    (&[MarkDown("heavy")], "light", &["light"]),
                ],
            ),
            (
                "the heavy lane is down and comes back",
                BOTH,
                &[
                    (&[Up(&["light"])], "light", BOTH),
                    (&[], "light", &[]),
                    (&[Up(BOTH), Wait(70.0)], "heavy", &["heavy"]),
                ],
            ),
            (
                "the floor answers even when down",
                BOTH,
                &[(&[], "light", BOTH)],
            ),
            (
                "only the light lane",
                &["light"],
                &[(&[Up(BOTH)], "light", &["light"])],
            ),
            (
                "a busy lane comes before the floor",
                ALL,
                &[
                    (&[Up(ALL)], "big", &["big"]),
                    (&[Busy(&["big"])], "heavy", &["heavy"]),
                    (&[Busy(&["big", "heavy"])], "big", &[]),
                ],
            ),
            (
                "one lane above the floor is not asked whether it is busy",
                BOTH,
                &[(&[Up(BOTH), Busy(&["heavy"])], "heavy", &["heavy"])],
            ),
            (
                "a lane that does not exist is left out",
                &["gone", "light"],
                &[(&[Up(BOTH)], "light", &["light"])],
            ),
            (
                "a chain without lanes",
                &["gone"],
                &[(&[Up(BOTH)], "", &[])],
            ),
        ];
        for (label, chain, steps) in picks {
            let b = bench(chain);
            for (at, (happens, id, probed)) in steps.iter().enumerate() {
                b.make(happens);
                assert_eq!(b.pick().await, want(id, probed), "{label}, step {at}");
            }
        }

        // After a failed request: (label, chain, ready before the first pick and after it, tried, offered, probed).
        let light = &["light"][..];
        let all = &["light", "heavy", "big"][..];
        for (label, chain, before, after, tried, id, probed) in [
            // The heavy lane is probed although it rests.
            ("back", BOTH, light, BOTH, light, "heavy", &["heavy"][..]),
            ("all were tried", BOTH, light, BOTH, all, "", &[]),
            ("light only", light, light, BOTH, light, "", &[]),
            ("none is ready", BOTH, &[], &[], light, "", &["heavy"]),
            (
                "twice",
                &["heavy", "heavy", "light"],
                &[],
                &[],
                &[],
                "",
                BOTH,
            ),
            (
                "an alias",
                &["heavy", "alias"],
                &[],
                &[],
                &[],
                "",
                &["heavy"],
            ),
        ] {
            let b = bench(chain);
            b.make(&[Up(before)]);
            b.pick().await;
            b.make(&[Up(after)]);
            let lanes = b.resolver.lanes.iter();
            let tried: Vec<_> = lanes
                .filter(|lane| tried.contains(&lane.id.as_str()))
                .map(|lane| (format!("{}/", lane.url), lane.model.clone()))
                .collect();
            assert_eq!(b.other(&tried).await, want(id, probed), "{label}");
            if !tried.is_empty() {
                let health = &b.resolver.snapshot()["health"];
                assert_eq!(health["light"][1], false, "{label}: the tried lane is down");
            }
        }

        let b = bench(BOTH);
        b.make(&[Up(light)]);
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

    #[test]
    fn a_lane_is_known_by_the_model_it_lists() {
        for (status, listing, known) in [
            (200, json!({"data": [{"id": "m"}]}), true),
            (200, json!({"data": [{"id": "x"}, {"id": "m"}]}), true),
            (503, json!({"data": [{"id": "m"}]}), false),
            (200, json!({"data": []}), false),
            (200, json!({"data": [{"id": "x"}]}), false),
            (200, json!({}), false),
            (200, json!([]), false),
            (200, json!({"data": ["m"]}), false),
        ] {
            assert_eq!(
                serves_model(status, &listing, "m"),
                known,
                "{status} {listing}"
            );
        }
    }
}
