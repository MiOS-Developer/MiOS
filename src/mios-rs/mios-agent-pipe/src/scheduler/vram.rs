// AI-hint: Checks host load, kernel pressure and graphics memory against their limits, counts the calls in flight on each model, and puts idle heavy engines to sleep.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/vram.py, src/mios-rs/mios-agent-pipe/src/vram_scheduler.rs, src/mios-rs/mios-agent-pipe/src/scheduler/blades.rs, src/mios-rs/mios-agent-pipe/src/psi.rs
use super::blades::{self, Capacity};
use crate::{
    app::{App, Part},
    http,
    kernel::config::{dispatch_num, env_set, env_str, toml_section},
    psi::PsiSampler,
    py,
    routing::agentreg::{agent_lane, AgentRegistry},
    vram_scheduler::{setting, DispatchKnobs},
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock},
    time::Duration,
};

/// What the host and its graphics memory may be filled to, and whether heavy engines may sleep.
struct Limits {
    vram_budget_mb: i64,
    load_ceil: f64,
    mem_pct: f64,
    /// Judge each endpoint by the limits of the machine it is on.
    multiblade: bool,
    sleep: bool,
    sleep_level: i64,
}

impl Part for Limits {
    fn build(app: &App) -> Self {
        let whole = |key: &str, default: i64| {
            let Some(text) = env_set(app, key) else {
                return default;
            };
            py::int(&Value::String(text)).unwrap_or_else(|| {
                crate::warning!("{key} is not a number; using {default}");
                default
            })
        };
        let cpus = std::thread::available_parallelism().map_or(4, |cpus| cpus.get());
        let admission = toml_section(app, "admission");
        let multiblade = setting(
            app,
            &admission,
            "MIOS_MULTIBLADE_ENABLE",
            "multiblade_enable",
            "false",
        );
        Limits {
            vram_budget_mb: whole("MIOS_VRAM_BUDGET_MB", 23000),
            load_ceil: dispatch_num(
                app,
                "MIOS_ADMIT_LOAD_CEIL",
                "admit_load_ceil",
                (cpus.max(2) * 2) as f64,
            ),
            mem_pct: dispatch_num(app, "MIOS_ADMIT_MEM_PCT", "admit_mem_pct", 92.0),
            multiblade: matches!(
                multiblade.trim().to_lowercase().as_str(),
                "1" | "true" | "yes"
            ),
            sleep: matches!(
                env_str(app, "MIOS_VLLM_SLEEP_MODE", "false")
                    .to_lowercase()
                    .as_str(),
                "true" | "1" | "yes"
            ),
            sleep_level: whole("MIOS_VLLM_SLEEP_LEVEL", 1),
        }
    }
}

/// Which machine each agent's endpoint is on, and what each machine can hold.
struct Topology(RwLock<Arc<Blades>>);

struct Blades {
    local: String,
    pool: HashMap<String, Capacity>,
    endpoints: HashMap<String, String>,
}

impl Blades {
    fn of(app: &App, registry: &Value) -> Self {
        let limits = app.part::<Limits>();
        let local = blades::local_blade_name(app);
        Blades {
            pool: blades::load_blade_pool(
                app,
                &local,
                limits.vram_budget_mb,
                Some(limits.load_ceil),
            ),
            endpoints: blades::endpoint_blade_map(registry, &local),
            local,
        }
    }

    fn registered(app: &App) -> Arc<Self> {
        let agents = app.part::<AgentRegistry>().all();
        Arc::new(Self::of(app, &Value::Object((*agents).clone())))
    }
}

impl Part for Topology {
    fn build(app: &App) -> Self {
        Topology(RwLock::new(Blades::registered(app)))
    }
}

fn topology(app: &App) -> Arc<Blades> {
    let held = app.part::<Topology>();
    let now = held.0.read().unwrap_or_else(PoisonError::into_inner);
    now.clone()
}

/// Work out again which machine each registered agent is on. Call it after the agent registry changes. Blocking.
pub fn rebuild_blade_topology(app: &Arc<App>) {
    let now = Blades::registered(app);
    let held = app.part::<Topology>();
    *held.0.write().unwrap_or_else(PoisonError::into_inner) = now;
}

/// The calls in flight by endpoint and model, and the endpoints whose engine was put to sleep.
#[derive(Default)]
struct Engines(Mutex<EngineState>);

#[derive(Default)]
struct EngineState {
    active: HashMap<(String, String), usize>,
    asleep: HashSet<String>,
}

impl Part for Engines {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

impl Engines {
    fn lock(&self) -> MutexGuard<'_, EngineState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One call in flight on a model, from `model_active`. Dropping it takes back the count.
#[must_use]
pub struct ActiveModel {
    engines: Arc<Engines>,
    /// None when the endpoint or the model is empty.
    counted: Option<(String, String)>,
}

impl Drop for ActiveModel {
    fn drop(&mut self) {
        let Some(key) = self.counted.take() else {
            return;
        };
        let mut state = self.engines.lock();
        if let Some(calls) = state.active.get_mut(&key) {
            *calls -= 1;
            if *calls == 0 {
                state.active.remove(&key);
            }
        }
    }
}

/// Python's `_model_active(ep, model, 1, est_mb)`; the matching `-1` call is the drop of the result.
/// Wakes a sleeping engine first. An empty `ep` or `model` counts nothing. The estimate reserves
/// nothing: no check reads what the Python reserves here.
pub fn model_active<'a>(
    app: &'a Arc<App>,
    ep: &'a str,
    model: &'a str,
    _est_mb: i64,
) -> BoxFuture<'a, ActiveModel> {
    Box::pin(async move {
        let engines = app.part::<Engines>();
        if ep.is_empty() || model.is_empty() {
            return ActiveModel {
                engines,
                counted: None,
            };
        }
        let asleep = engines.lock().asleep.contains(ep);
        if asleep && post(&format!("{}/wake_up", engine_root(ep))).await {
            engines.lock().asleep.remove(ep);
        }
        let key = (ep.to_owned(), norm_model_tag(model));
        *engines.lock().active.entry(key.clone()).or_default() += 1;
        ActiveModel {
            engines,
            counted: Some(key),
        }
    })
}

/// Free the graphics memory of the engine at `ep` by putting it to sleep, its weights moved to main memory;
/// true when it now sleeps. Never while a call is in flight, nor unless MIOS_VLLM_SLEEP_MODE is on.
pub fn sleep_idle_engine<'a>(app: &'a Arc<App>, ep: &'a str) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let limits = app.part::<Limits>();
        let engines = app.part::<Engines>();
        if !limits.sleep || ep.is_empty() {
            return false;
        }
        {
            let state = engines.lock();
            if state.asleep.contains(ep) || state.active.keys().any(|(at, _)| at == ep) {
                return false;
            }
        }
        let level = limits.sleep_level;
        let slept = post(&format!("{}/sleep?level={level}", engine_root(ep))).await;
        if slept {
            engines.lock().asleep.insert(ep.to_owned());
        }
        slept
    })
}

/// The engine serves /sleep and /wake_up beside /v1, not under it.
fn engine_root(ep: &str) -> &str {
    let ep = ep.trim_end_matches('/');
    ep.strip_suffix("/v1").unwrap_or(ep)
}

async fn post(url: &str) -> bool {
    let request = http::Request::new("POST", url)
        .timeout(30.0)
        .redirects(true);
    // The request alone would allow the time once to connect and once more to answer.
    tokio::time::timeout(Duration::from_secs(30), request.send())
        .await
        .is_ok_and(|sent| sent.is_ok_and(|answer| answer.ok()))
}

/// The kernel's pressure readings under `psi`. The Python meant to give load and memory too, but its
/// cache asks itself for them, so they are always missing. Adding `routing::portal::host_stats` here
/// would bring the load and memory limits below into force.
pub fn host_stats_cached(app: &Arc<App>) -> Value {
    json!({"psi": app.part::<PsiSampler>().get_metrics_dict()})
}

/// Whether the load or memory in `stats` is over its limit; a missing reading is not.
fn over_limit(stats: &Value, load_ceil: f64, mem_pct: f64) -> bool {
    let load = py::float(&stats["load"][0]).unwrap_or(0.0);
    let memory = py::float(&stats["mem_used_pct"]).unwrap_or(0.0);
    load > load_ceil || memory > mem_pct
}

/// Whether load or memory is over its admission limit, or the kernel reports critical pressure.
pub fn over_global_ceiling(app: &Arc<App>) -> bool {
    let limits = app.part::<Limits>();
    app.part::<PsiSampler>().is_critical()
        || over_limit(&host_stats_cached(app), limits.load_ceil, limits.mem_pct)
}

/// The load and memory limits of the endpoint's own machine; false for another machine. Unlike
/// `over_global_ceiling` it does not look at pressure.
fn over_blade_ceiling(app: &Arc<App>, ep: &str) -> bool {
    let limits = app.part::<Limits>();
    let blades = topology(app);
    let blade = blades::blade_for_endpoint(&blades.endpoints, ep, &blades.local);
    let load_ceil = blades.pool.get(&blade).and_then(|blade| blade.load_ceil);
    blade == blades.local
        && over_limit(
            &host_stats_cached(app),
            load_ceil.unwrap_or(limits.load_ceil),
            limits.mem_pct,
        )
}

/// Whether a call to `ep` should wait for the host to become less busy.
pub fn over_ceiling(app: &Arc<App>, ep: &str) -> bool {
    if app.part::<Limits>().multiblade {
        over_blade_ceiling(app, ep)
    } else {
        over_global_ceiling(app)
    }
}

/// The graphics memory (MB) a model may be loaded into on `ep`.
pub fn blade_vram_budget(app: &Arc<App>, ep: &str) -> i64 {
    let limits = app.part::<Limits>();
    if !limits.multiblade {
        return limits.vram_budget_mb;
    }
    let blades = topology(app);
    let blade = blades::blade_for_endpoint(&blades.endpoints, ep, &blades.local);
    blades::blade_vram_budget(&blades.pool, &blade, limits.vram_budget_mb)
}

/// Does nothing: it would unload models at the start of a turn, but no lane reports which it holds.
pub fn vram_checkpoint<'a>(_app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async {})
}

/// A model name with `:latest` when it has no tag.
pub fn norm_model_tag(name: &str) -> String {
    let name = name.trim();
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("{name}:latest")
    }
}

/// The priority of an agent's lane, lower for an agent that only does research.
pub fn dispatch_priority(app: &Arc<App>, cfg: &Value) -> f64 {
    let knobs = app.part::<DispatchKnobs>();
    let lane = agent_lane(app, cfg).to_lowercase();
    let base = [lane.as_str(), "_default"]
        .iter()
        .find_map(|lane| knobs.lane_priority.get(*lane))
        .copied()
        .unwrap_or(5.0);
    if py::truthy(&cfg["research_only"]) {
        (base - 2.0).max(1.0)
    } else {
        base
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Give `app` this agent registry in place of the configured one.
    pub(crate) fn agents(app: &Arc<App>, registry: Value) {
        let blades = Blades::of(app, &registry);
        assert!(app.preset(Topology(RwLock::new(Arc::new(blades)))));
    }

    /// An engine that answers every request with `status`: its /v1 endpoint and the paths asked for.
    pub(crate) async fn engine(status: u16) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ep = format!("http://{}/v1", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.windows(4).any(|end| end == b"\r\n\r\n") {
                    head.push(stream.read_u8().await.unwrap());
                }
                let line = String::from_utf8(head).unwrap();
                let length = line
                    .to_ascii_lowercase()
                    .matches("content-length: 0\r\n")
                    .count();
                assert!(length == 1 || line.starts_with("GET"), "{line}");
                let words: Vec<_> = line.split(' ').take(2).collect();
                seen.lock().unwrap().push(words.join(" "));
                let answer = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        (ep, calls)
    }

    #[tokio::test]
    async fn an_idle_heavy_engine_sleeps_wakes_and_takes_adapters_only_when_allowed() {
        let sleepy = |level| {
            let env = [
                ("MIOS_VLLM_SLEEP_MODE", "true"),
                ("MIOS_VLLM_SLEEP_LEVEL", level),
            ];
            App::for_test("", &env)
        };
        for level in ["1", "2"] {
            let (ep, calls) = engine(200).await;
            let app = sleepy(level);
            let busy = model_active(&app, &ep, "m", 0).await;
            let more = model_active(&app, &ep, "m:latest", 0).await;
            drop(busy);
            assert!(!sleep_idle_engine(&app, &ep).await, "a call in flight");
            drop(more);
            assert!(
                app.part::<Engines>().lock().active.is_empty(),
                "every call taken back"
            );
            assert!(calls.lock().unwrap().is_empty(), "nothing to wake");

            assert!(sleep_idle_engine(&app, &ep).await, "idle");
            assert!(!sleep_idle_engine(&app, &ep).await, "asleep already");
            drop(model_active(&app, &ep, "", 0).await);
            let slept = format!("POST /sleep?level={level}");
            assert_eq!(
                *calls.lock().unwrap(),
                [slept.as_str()],
                "no model, no wake"
            );
            drop(model_active(&app, &ep, "m", 0).await);
            drop(model_active(&app, &ep, "m", 0).await);
            assert_eq!(
                *calls.lock().unwrap(),
                [slept.as_str(), "POST /wake_up"],
                "woken once"
            );
        }

        let (ep, calls) = engine(500).await;
        let app = sleepy("1");
        assert!(!sleep_idle_engine(&app, &ep).await, "refused");
        drop(model_active(&app, &ep, "m", 0).await);
        assert_eq!(*calls.lock().unwrap(), ["POST /sleep?level=1"], "refused");
        for (label, env) in [
            ("default", &[][..]),
            ("off", &[("MIOS_VLLM_SLEEP_MODE", "false")]),
        ] {
            assert!(
                !sleep_idle_engine(&App::for_test("", env), &ep).await,
                "{label}"
            );
            assert_eq!(calls.lock().unwrap().len(), 1, "{label}");
        }

        // Adapters are loaded only while the host runs a single heavy engine.
        let heavy = axum::Router::new().route(
            "/v1/load_lora_adapter",
            axum::routing::post(|body: String| async move { body }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, heavy).await });
        let wanted = json!({"lora_name": "coding", "lora_path": "/path"});
        let refused =
            json!({"error": "LoRA loading is only supported when heavy_engine_mode is 'single'"});
        for (mode, status, answer) in [("dual", 400, &refused), ("single", 200, &wanted)] {
            let env = [
                ("MIOS_CONVERGE_INFERENCE_HEAVY_ENGINE_MODE", mode),
                ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY", backend.as_str()),
            ];
            let request = axum::http::Request::post("/v1/inference/lora/load")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(wanted.to_string()))
                .unwrap();
            let router = crate::server::ops::router().with_state(App::for_test("", &env));
            let got = tower::ServiceExt::oneshot(router, request).await.unwrap();
            assert_eq!(got.status(), status, "{mode}");
            let body = axum::body::to_bytes(got.into_body(), 4096).await.unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body, *answer, "{mode}");
        }
    }

    #[test]
    fn budgets_limits_and_priorities() {
        let toml = "[identity]\nhostname = 'ws'\n[blades]\nfar = {vram_budget_mb = 8000}\n\
                    [admission]\nmultiblade_enable = ";
        for (switch, budget) in [("true", 8000), ("false", 24000)] {
            let app = App::for_test(
                &format!("{toml}{switch}"),
                &[("MIOS_VRAM_BUDGET_MB", "24000")],
            );
            agents(
                &app,
                json!({"node:a": {"endpoint": "http://h:1/v1", "blade": "far"}}),
            );
            for (ep, budget) in [("http://h:1/v1", budget), ("http://h:2/v1", 24000)] {
                let got = blade_vram_budget(&app, ep);
                assert_eq!(got, budget, "{ep}, multiblade {switch}");
            }
        }

        for (stats, over) in [
            (json!({"load": ["9.5", "1", "1"], "mem_used_pct": 92}), true),
            (
                json!({"load": ["8.0", "9", "9"], "mem_used_pct": 92}),
                false,
            ),
            (json!({"mem_used_pct": 93}), true),
            (json!({"psi": {}}), false),
        ] {
            assert_eq!(over_limit(&stats, 8.0, 92.0), over, "{stats}");
        }

        let own = "[dispatch]\nlane_priority = 'gpu:9'";
        for (toml, cfg, priority) in [
            ("", json!({"lane": "GPU"}), 8.0),
            ("", json!({"lane": "mobile", "research_only": true}), 1.0),
            ("", json!({"lane": "cpu", "research_only": 1}), 5.0),
            ("", json!({"lane": "unknown"}), 8.0),
            (own, json!({"lane": "cpu"}), 5.0),
        ] {
            let app = App::for_test(toml, &[]);
            assert_eq!(dispatch_priority(&app, &cfg), priority, "{toml} {cfg}");
        }
    }
}
