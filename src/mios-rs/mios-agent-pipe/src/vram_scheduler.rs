// AI-hint: Decides when a model call may start: a limit on calls per lane and per endpoint, and a bounded wait for host load and graphics memory.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/vram_scheduler.py, src/mios-rs/mios-agent-pipe/src/scheduler/vram.rs, src/mios-rs/mios-agent-pipe/src/scheduler/slo.rs
use crate::{
    app::{App, Part},
    kernel::config::{dispatch_num, env_set, env_str, Config},
    py,
    scheduler::{slo, vram},
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc, Mutex, PoisonError,
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The variable, else `table[key]`, else `default`, as text.
pub(crate) fn setting(app: &App, table: &Value, env: &str, key: &str, default: &str) -> String {
    env_set(app, env)
        .or_else(|| table.get(key).map(py::str))
        .unwrap_or_else(|| default.to_owned())
}

/// The `[dispatch]` settings this module reads for itself and others; the environment wins.
pub struct DispatchKnobs {
    pub nodes_research_only: bool,
    pub vram_reclaim_idle: bool,
    /// By lane, with a `_default`.
    pub lane_priority: HashMap<String, f64>,
}

impl Part for DispatchKnobs {
    fn build(app: &App) -> Self {
        let config = app.part::<Config>();
        let read = |env, key, default| setting(app, &config.dispatch, env, key, default);
        let word = |env, key, default| read(env, key, default).trim().to_lowercase();
        DispatchKnobs {
            nodes_research_only: matches!(
                word("MIOS_NODES_RESEARCH_ONLY", "nodes_research_only", "false").as_str(),
                "1" | "true" | "yes"
            ),
            vram_reclaim_idle: !matches!(
                word("MIOS_VRAM_RECLAIM_IDLE", "vram_reclaim_idle", "true").as_str(),
                "0" | "false" | "no" | "off"
            ),
            lane_priority: parse_lane_priority(&read(
                "MIOS_LANE_PRIORITY",
                "lane_priority",
                "gpu:8,cpu:7,accelerator:6,igpu:3,mobile:2,_default:5",
            )),
        }
    }
}

fn parse_lane_priority(text: &str) -> HashMap<String, f64> {
    let mut out = HashMap::from([("_default".to_owned(), 5.0)]);
    for (lane, priority) in text.split(',').filter_map(|part| part.split_once(':')) {
        if let Some(priority) = py::float(&Value::from(priority)) {
            out.insert(lane.trim().to_lowercase(), priority);
        }
    }
    out
}

/// When a call must wait, and when it is refused.
struct Admission {
    shed: bool,
    enabled: bool,
    max_wait_s: f64,
    /// Load a model beside others only while they fit the budget together.
    coload: bool,
    reserve_mb: i64,
    est_mb: i64,
}

impl Part for Admission {
    fn build(app: &App) -> Self {
        let config = app.part::<Config>();
        let word = |env, key| setting(app, &config.dispatch, env, key, "false").to_lowercase();
        Admission {
            shed: !matches!(
                word("MIOS_SLO_SHED_ENABLE", "slo_shed_enable").trim(),
                "false" | "0" | "no" | "off" | ""
            ),
            enabled: matches!(
                word("MIOS_ADMIT_ENABLE", "admit_enable").as_str(),
                "1" | "true" | "yes"
            ),
            max_wait_s: dispatch_num(app, "MIOS_ADMIT_MAX_WAIT", "admit_max_wait", 8.0),
            coload: !matches!(
                env_str(app, "MIOS_VRAM_COLOAD", "true")
                    .to_lowercase()
                    .as_str(),
                "false" | "0" | "no"
            ),
            reserve_mb: dispatch_num(
                app,
                "MIOS_VRAM_COLOAD_RESERVE_MB",
                "vram_coload_reserve_mb",
                3000,
            ),
            est_mb: dispatch_num(app, "MIOS_VRAM_COLOAD_EST_MB", "vram_coload_est_mb", 5000),
        }
    }
}

/// A limit on calls at the same time that can also tell how many are waiting.
pub struct Gate {
    permits: Arc<Semaphore>,
    waiting: AtomicUsize,
}

/// One caller in a gate's queue; it leaves the queue when it goes ahead or gives up.
struct Waiting(Arc<Gate>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Relaxed);
    }
}

impl Gate {
    fn new(limit: i64) -> Arc<Gate> {
        let limit = usize::try_from(limit).unwrap_or(1);
        Arc::new(Gate {
            permits: Arc::new(Semaphore::new(limit.clamp(1, Semaphore::MAX_PERMITS))),
            waiting: AtomicUsize::new(0),
        })
    }

    /// `async with gate`: the place is given back when the result is dropped.
    pub fn acquire(self: &Arc<Self>) -> BoxFuture<'static, OwnedSemaphorePermit> {
        let gate = self.clone();
        Box::pin(async move {
            if let Ok(permit) = gate.permits.clone().try_acquire_owned() {
                return permit;
            }
            gate.waiting.fetch_add(1, Relaxed);
            let place = Waiting(gate);
            match place.0.permits.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => unreachable!("a gate is never closed"),
            }
        })
    }
    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }
    pub fn queued(&self) -> usize {
        self.waiting.load(Relaxed)
    }
}

#[derive(Default)]
struct Gates {
    lanes: Mutex<BTreeMap<String, Arc<Gate>>>,
    endpoints: Mutex<HashMap<String, Arc<Gate>>>,
}

impl Part for Gates {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// The gate of one hardware lane, engine or node; "" means "gpu".
pub fn lane_sem(app: &Arc<App>, key: &str) -> Arc<Gate> {
    let key = Some(key.trim().to_lowercase())
        .filter(|key| !key.is_empty())
        .unwrap_or_else(|| "gpu".into());
    let limit = || {
        let own = key.replace('-', "_");
        let agents = dispatch_num(app, "MIOS_AGENT_CONCURRENCY", "agent_concurrency", 3);
        let general = dispatch_num(
            app,
            "MIOS_AGENT_LANE_CONCURRENCY",
            "lane_concurrency",
            agents,
        );
        dispatch_num(
            app,
            &format!("MIOS_AGENT_LANE_CONCURRENCY_{}", own.to_uppercase()),
            &format!("lane_concurrency_{own}"),
            general,
        )
    };
    let gates = app.part::<Gates>();
    let mut lanes = gates.lanes.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(gate) = lanes.get(&key) {
        return gate.clone();
    }
    let gate = Gate::new(limit());
    lanes.insert(key, gate.clone());
    gate
}

/// Every lane gate made so far, sorted by lane (Python's `_LANE_SEMS`).
pub fn lane_sems(app: &Arc<App>) -> Vec<(String, Arc<Gate>)> {
    let gates = app.part::<Gates>();
    let lanes = gates.lanes.lock().unwrap_or_else(PoisonError::into_inner);
    lanes
        .iter()
        .map(|(lane, gate)| (lane.clone(), gate.clone()))
        .collect()
}

/// The gate of the inference server at `ep`, shared by all URLs with the same `endpoint_key`.
pub fn endpoint_sem(app: &Arc<App>, ep: &str) -> Arc<Gate> {
    let key = Some(endpoint_key(ep))
        .filter(|key| !key.is_empty())
        .unwrap_or_else(|| "default".into());
    let limit = || {
        dispatch_num(
            app,
            "MIOS_AGENT_ENDPOINT_CONCURRENCY",
            "endpoint_concurrency",
            2,
        )
    };
    let gates = app.part::<Gates>();
    let mut endpoints = gates
        .endpoints
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let gate = endpoints.entry(key).or_insert_with(|| Gate::new(limit()));
    gate.clone()
}

/// The `host:port` of a URL, or the text after the scheme when there is no host.
pub fn endpoint_key(ep: &str) -> String {
    let rest = ep.split_once("://").map_or(ep, |(_, rest)| rest);
    match rest.split_once('/') {
        Some((host, _)) if !host.is_empty() => host.to_owned(),
        _ => rest.to_owned(),
    }
}

/// The call was refused because the host is busy; it holds the service class. The caller drops that node.
#[derive(Clone, Debug, PartialEq)]
pub struct SloShed(pub String);

/// Wait until a call to `model` on `ep` fits the host's load and graphics memory, up to the configured
/// time, then let it go ahead. A foreground call is never refused. `est_mb` 0 means unknown.
/// No lane reports which models it holds, so every model counts as not loaded and as the only one.
pub fn admit<'a>(
    app: &'a Arc<App>,
    ep: &'a str,
    model: &'a str,
    priority: f64,
    est_mb: i64,
    foreground: bool,
) -> BoxFuture<'a, Result<(), SloShed>> {
    Box::pin(async move {
        let rules = app.part::<Admission>();
        if rules.shed {
            let class = slo::classify(app, foreground);
            if slo::should_shed(class, vram::over_global_ceiling(app)) {
                return Err(SloShed(class.to_owned()));
            }
        }
        if !rules.enabled {
            return Ok(());
        }
        let start = Instant::now();
        let left = || rules.max_wait_s - start.elapsed().as_secs_f64();
        let sleep = |seconds: f64| {
            let time = Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(Duration::MAX);
            tokio::time::sleep(time)
        };
        let backoff = ((10.0 - priority) * 0.1).max(0.15);
        while vram::over_ceiling(app, ep) && left() > 0.0 {
            sleep(backoff.min(left())).await;
        }
        let est = if est_mb == 0 { rules.est_mb } else { est_mb };
        let fits = est.saturating_add(rules.reserve_mb) <= vram::blade_vram_budget(app, ep);
        if !model.is_empty() && rules.coload && !fits && left() > 0.0 {
            if app.part::<DispatchKnobs>().vram_reclaim_idle {
                vram::sleep_idle_engine(app, ep).await;
            }
            sleep(left()).await;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler::vram::tests::{agents, engine};
    use serde_json::json;

    #[tokio::test]
    async fn settings_keys_and_shared_gates() {
        let toml = "[dispatch]\nnodes_research_only = true\nvram_reclaim_idle = 'false'\n\
                    lane_priority = 'gpu:9, CPU : 1_0,bad,x:y,_default:4'";
        let knobs = App::for_test(toml, &[]).part::<DispatchKnobs>();
        assert!(knobs.nodes_research_only, "from the table");
        assert!(!knobs.vram_reclaim_idle, "from the table");
        let lanes = [("gpu", 9.0), ("cpu", 10.0), ("_default", 4.0)];
        assert_eq!(
            knobs.lane_priority,
            lanes.map(|(k, v)| (k.to_owned(), v)).into(),
            "unreadable lanes are left out"
        );
        let app = App::for_test(toml, &[("MIOS_NODES_RESEARCH_ONLY", "false")]);
        let knobs = app.part::<DispatchKnobs>();
        assert!(!knobs.nodes_research_only, "the environment wins");

        for (ep, key) in [
            ("http://localhost:11434/v1", "localhost:11434"),
            ("127.0.0.1:8000/api", "127.0.0.1:8000"),
            ("http:///v1", "/v1"),
            ("", ""),
        ] {
            assert_eq!(endpoint_key(ep), key, "{ep:?}");
        }

        let app = App::for_test(
            "[dispatch]\nlane_concurrency = 5\nlane_concurrency_my_lane = 1\nendpoint_concurrency = 0",
            &[("MIOS_AGENT_LANE_CONCURRENCY_CPU", "2")],
        );
        for (lane, limit) in [("", 5), ("cpu", 2), (" My-Lane ", 1)] {
            assert_eq!(lane_sem(&app, lane).available(), limit, "{lane:?}");
        }
        let lanes: Vec<_> = lane_sems(&app).into_iter().map(|(lane, _)| lane).collect();
        assert_eq!(lanes, ["cpu", "gpu", "my-lane"], "gates made so far");

        let gate = endpoint_sem(&app, "http://h:1/v1");
        let other = endpoint_sem(&app, "http://h:1/other");
        assert!(Arc::ptr_eq(&gate, &other), "one gate for a server");
        let first = gate.acquire().await;
        let mut second = gate.acquire();
        let short = Duration::from_millis(20);
        assert!(tokio::time::timeout(short, &mut second).await.is_err());
        let gone = tokio::time::timeout(short, gate.acquire()).await;
        assert!(gone.is_err());
        let state = || (gate.available(), gate.queued());
        assert_eq!(state(), (0, 1), "one waits, one gave up");
        drop(first);
        let second = second.await;
        assert_eq!(state(), (0, 0), "the one that waited has the place");
        drop(second);
        assert_eq!(state(), (1, 0), "the place is free again");
    }

    #[tokio::test]
    async fn a_call_that_does_not_fit_waits_its_time_and_then_goes_ahead() {
        let (ep, calls) = engine(200).await;
        let on = "[dispatch]\nadmit_enable = true\nadmit_max_wait = 0.4";
        let blades = format!("{on}\n[admission]\nmultiblade_enable = true");
        let shed = "[dispatch]\nslo_shed_enable = 'on'";
        // 20000 + the 3000 kept free is exactly the default budget.
        let sizes: &[_] = &[
            ("m", 20000, false),
            ("m", 0, false),
            ("", 99999, false),
            ("m", 20001, true),
        ];
        let huge: &[_] = &[("m", 99999, false)];
        for (label, toml, more, tries) in [
            ("one machine", on, None, sizes),
            ("several machines", &blades, None, sizes),
            ("admission off", on, Some(("MIOS_ADMIT_ENABLE", "no")), huge),
            (
                "no limit on loading beside",
                on,
                Some(("MIOS_VRAM_COLOAD", "0")),
                huge,
            ),
            (
                "shedding on, host not over its limit",
                shed,
                None,
                &[("m", 0, false)],
            ),
        ] {
            let mut env = vec![("MIOS_VLLM_SLEEP_MODE", "1")];
            env.extend(more);
            let app = App::for_test(toml, &env);
            agents(&app, json!({}));
            for &(model, est_mb, waits) in tries {
                let start = Instant::now();
                let admitted = admit(&app, &ep, model, 5.0, est_mb, false).await;
                let took = start.elapsed().as_secs_f64();
                let row = format!("{label}, {model:?} with {est_mb} MB took {took}");
                assert_eq!(admitted, Ok(()), "{row}");
                assert!(if waits { took >= 0.39 } else { took < 0.3 }, "{row}");
                let slept: &[&str] = if waits { &["POST /sleep?level=1"] } else { &[] };
                assert_eq!(calls.lock().unwrap().split_off(0), slept, "{row}");
            }
        }
    }
}
