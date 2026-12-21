// AI-hint: Chooses the first reachable, free inference lane of a chain, with cached health and a cooldown after a failure.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/lanes.py, src/mios-rs/mios-agent-pipe/src/routing/lanes_resolver.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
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
    /// Lane id -> (monotonic seconds of the probe, whether it answered).
    seen: HashMap<String, (f64, bool)>,
    /// Lane id -> monotonic seconds until which it is not probed.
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
    health: Mutex<Health>,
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
            health: Mutex::default(),
        }
    }

    /// The first reachable free lane of the role's chain (an unknown role uses "heavy"), else a busy one, else the
    /// floor. None only when the chain has no lanes.
    pub fn pick<'a>(&'a self, app: &'a Arc<App>, role: &'a str) -> BoxFuture<'a, Option<Lane>> {
        Box::pin(async move { todo!("port") })
    }

    /// After a failed request: a freshly probed lane whose (url, model) is not among `attempted`, which are marked down.
    pub fn pick_alternative<'a>(
        &'a self,
        app: &'a Arc<App>,
        role: &'a str,
        attempted: &'a [(String, String)],
    ) -> BoxFuture<'a, Option<Lane>> {
        Box::pin(async move { todo!("port") })
    }

    /// Put a lane on cooldown, so that the next pick passes it over.
    pub fn mark_down(&self, lane_id: &str) {
        todo!("port")
    }

    /// `{"lanes", "chains", "health", "cooldown_until"}` for the cluster health report.
    pub fn snapshot(&self) -> Value {
        todo!("port")
    }
}
