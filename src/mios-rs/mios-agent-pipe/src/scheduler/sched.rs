// AI-hint: The priority-ordered concurrency gate, turn priority scoring, and the lane choices made from an agent's configuration.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/sched.py, src/mios-rs/mios-agent-pipe/src/scheduler/admission.rs, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs
use crate::{
    app::{App, Part},
    kernel::config::{cfg_num, dispatch_num, env_set, env_str, toml_section, Config},
    py,
    routing::agentreg,
    scheduler::admission,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Instant,
};
use tokio::sync::oneshot;

/// The variable, else `table[key]`, else `default`: trimmed and in lower case. Each switch lists its own words.
pub(crate) fn setting_word(
    app: &App,
    table: &Value,
    env: &str,
    key: &str,
    default: &str,
) -> String {
    env_set(app, env)
        .or_else(|| table.get(key).map(py::str))
        .unwrap_or_else(|| default.to_owned())
        .trim()
        .to_lowercase()
}

/// A bounded gate that serves the highest priority first, then the oldest. `app.part::<PriorityGate>()` is the
/// process-wide one (server.py's `_GLOBAL_PRIORITY_GATE`).
pub struct PriorityGate {
    cap: usize,
    starvation_s: f64,
    tenant_cap: usize,
    queue: Mutex<Queue>,
}

struct Queue {
    available: usize,
    next: u64,
    /// By arrival.
    waiters: BTreeMap<u64, Waiter>,
    /// Permits each tenant holds; only kept when `tenant_cap` is set.
    tenants: HashMap<String, usize>,
}

struct Waiter {
    priority: f64,
    since: Instant,
    tenant: Option<String>,
    grant: oneshot::Sender<Permit>,
}

impl Part for PriorityGate {
    fn build(app: &App) -> Self {
        let cpus = std::thread::available_parallelism().map_or(8, |n| n.get() as i64);
        let admission = toml_section(app, "admission");
        let quota = setting_word(
            app,
            &admission,
            "MIOS_TENANT_QUOTA_ENABLE",
            "tenant_quota_enable",
            "false",
        );
        let tenant_cap = if matches!(quota.as_str(), "1" | "true" | "yes") {
            let env = "MIOS_TENANT_MAX_CONCURRENCY";
            cfg_num(app, &admission, env, "tenant_max_concurrency", 0)
        } else {
            0
        };
        let starvation_ms = dispatch_num(
            app,
            "MIOS_PRIORITY_STARVATION_MS",
            "priority_starvation_ms",
            4000.0,
        );
        PriorityGate::new(
            dispatch_num(
                app,
                "MIOS_GLOBAL_CONCURRENCY",
                "global_concurrency",
                (cpus - 4).max(8),
            ),
            starvation_ms / 1000.0,
            tenant_cap,
        )
    }
}

/// One permit of a `PriorityGate`. Dropping it is Python's `release()`: the next waiter gets it.
pub struct Permit {
    gate: Arc<PriorityGate>,
    tenant: Option<String>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.gate.release(self.tenant.as_deref());
    }
}

/// Takes the waiter out of the queue when its `acquire` ends, granted or given up.
struct Place {
    gate: Arc<PriorityGate>,
    seq: u64,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.gate.queue().waiters.remove(&self.seq);
    }
}

impl PriorityGate {
    /// A waiter older than `starvation_s` goes first (0 turns that off); `tenant_cap` 0 means no limit per tenant.
    pub fn new(permits: i64, starvation_s: f64, tenant_cap: i64) -> PriorityGate {
        let cap = usize::try_from(permits).unwrap_or(0).max(1);
        PriorityGate {
            cap,
            starvation_s: starvation_s.max(0.0),
            tenant_cap: usize::try_from(tenant_cap).unwrap_or(0),
            queue: Mutex::new(Queue {
                available: cap,
                next: 0,
                waiters: BTreeMap::new(),
                tenants: HashMap::new(),
            }),
        }
    }

    /// Whether `acquire` looks at its tenant.
    pub(super) fn limits_tenants(&self) -> bool {
        self.tenant_cap > 0
    }

    /// Dropping the future gives up the place in the queue. `tenant` None is never limited.
    pub fn acquire(
        self: &Arc<Self>,
        priority: f64,
        tenant: Option<String>,
    ) -> BoxFuture<'static, Permit> {
        let gate = self.clone();
        Box::pin(async move {
            let (place, granted) = {
                let mut queue = gate.queue();
                if queue.available > 0 && queue.waiters.is_empty() {
                    queue.available -= 1;
                    gate.count(&mut queue, tenant.as_deref());
                    drop(queue);
                    return Permit { gate, tenant };
                }
                let (grant, granted) = oneshot::channel();
                let seq = queue.next;
                queue.next += 1;
                let waiter = Waiter {
                    priority,
                    since: Instant::now(),
                    tenant,
                    grant,
                };
                queue.waiters.insert(seq, waiter);
                let gate = gate.clone();
                (Place { gate, seq }, granted)
            };
            match granted.await {
                Ok(permit) => permit,
                // Only `release` takes a waiter away, and it always sends.
                Err(_) => {
                    drop(place);
                    std::future::pending().await
                }
            }
        })
    }

    /// The priority of the waiter that would be served next.
    pub fn head_priority(&self) -> Option<f64> {
        let queue = self.queue();
        let seq = self.pick(&queue)?;
        Some(queue.waiters[&seq].priority)
    }

    /// `{"cap", "available", "in_flight", "queued", "head_priority"}`.
    pub fn stats(&self) -> Value {
        let (available, queued) = {
            let queue = self.queue();
            (queue.available, queue.waiters.len())
        };
        json!({
            "cap": self.cap,
            "available": available,
            "in_flight": self.cap - available,
            "queued": queued,
            "head_priority": self.head_priority(),
        })
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn count(&self, queue: &mut Queue, tenant: Option<&str>) {
        if let Some(tenant) = tenant.filter(|_| self.limits_tenants()) {
            *queue.tenants.entry(tenant.to_owned()).or_default() += 1;
        }
    }

    /// The next to serve: a starved waiter, else the highest priority among the tenants under their limit. When
    /// every tenant is at its limit the limit is ignored, so it can never stop the gate.
    fn pick(&self, queue: &Queue) -> Option<u64> {
        let (oldest, first) = queue.waiters.first_key_value()?;
        if self.starvation_s > 0.0 && first.since.elapsed().as_secs_f64() >= self.starvation_s {
            return Some(*oldest);
        }
        let best = |limited: bool| {
            let mut best: Option<(u64, f64)> = None;
            for (seq, waiter) in &queue.waiters {
                let full = |tenant| queue.tenants.get(tenant) >= Some(&self.tenant_cap);
                if limited && waiter.tenant.as_ref().is_some_and(full) {
                    continue;
                }
                if best.is_none_or(|(_, priority)| waiter.priority > priority) {
                    best = Some((*seq, waiter.priority));
                }
            }
            best.map(|(seq, _)| seq)
        };
        best(self.limits_tenants()).or_else(|| best(false))
    }

    /// Give the permit to the next waiter, else back to the pool.
    fn release(self: &Arc<Self>, tenant: Option<&str>) {
        let mut queue = self.queue();
        if let Some(held) = tenant.and_then(|tenant| queue.tenants.get_mut(tenant)) {
            *held -= 1;
            if *held == 0 {
                queue.tenants.retain(|_, held| *held > 0);
            }
        }
        let next = self.pick(&queue).and_then(|seq| queue.waiters.remove(&seq));
        let Some(next) = next else {
            queue.available += 1;
            return;
        };
        self.count(&mut queue, next.tenant.as_deref());
        // A waiter that gave up just now drops this permit, which locks the queue again.
        drop(queue);
        let _ = next.grant.send(Permit {
            gate: self.clone(),
            tenant: next.tenant,
        });
    }
}

/// The settings behind the lane choices, as the server started with them.
struct Lanes {
    tool_caps: HashMap<String, i64>,
    slow: HashSet<String>,
    slow_tool_cap: i64,
    default_tool_cap: i64,
    offload: bool,
}

impl Part for Lanes {
    fn build(app: &App) -> Self {
        let dispatch = toml_section(app, "dispatch");
        let cap = |env: &str, key: &str, default: i64| {
            let set = dispatch
                .get(key)
                .map_or_else(|| default.to_string(), py::str);
            let text = env_str(app, env, &set);
            if text.is_empty() {
                return default;
            }
            py::int(&Value::from(text)).unwrap_or_else(|| {
                crate::warning!("{env} / [dispatch].{key} is not a number; using {default}");
                default
            })
        };
        let caps = env_set(app, "MIOS_LANE_TOOL_CAP")
            .or_else(|| dispatch.get("lane_tool_cap").map(py::str))
            .unwrap_or_else(|| "igpu:15,mobile:15".into());
        let offload = setting_word(
            app,
            &app.part::<Config>().dispatch,
            "MIOS_DISPATCH_OFFLOAD_CPU",
            "offload_cpu",
            "false",
        );
        Lanes {
            tool_caps: admission::parse_lane_caps(&caps),
            slow: env_str(app, "MIOS_SLOW_LANES", "igpu,mobile,accelerator,cpu")
                .split(',')
                .map(|lane| lane.trim().to_owned())
                .filter(|lane| !lane.is_empty())
                .collect(),
            slow_tool_cap: cap("MIOS_SLOW_LANE_TOOL_CAP", "slow_lane_tool_cap", 12),
            default_tool_cap: cap("MIOS_DEFAULT_TOOL_CAP", "default_tool_cap", 24),
            offload: matches!(offload.as_str(), "1" | "true" | "yes"),
        }
    }
}

/// The most tools a worker on this lane is given; 0 is all of them.
pub fn lane_tool_cap(app: &Arc<App>, lane: &str) -> i64 {
    let lanes = app.part::<Lanes>();
    let lane = lane.trim().to_lowercase();
    if let Some(cap) = lanes.tool_caps.get(&lane) {
        *cap
    } else if lanes.slow_tool_cap > 0 && lanes.slow.contains(&lane) {
        lanes.slow_tool_cap
    } else {
        lanes.default_tool_cap
    }
}

/// Computes `Settings`' autonomous priority, so it must not read `Settings` itself.
pub fn resolve_autonomous_priority(app: &App) -> f64 {
    let set = env_set(app, "MIOS_AUTONOMOUS_PRIORITY")
        .map(Value::from)
        .or_else(|| {
            let config = app.part::<Config>();
            config.dispatch.get("autonomous_priority").cloned()
        })
        .unwrap_or_else(|| "low".into());
    py::float(&set).unwrap_or_else(|| match py::str(&set).trim().to_lowercase().as_str() {
        "normal" | "medium" => 5.0,
        "high" => 9.0,
        _ => 1.0,
    })
}

/// The light engine this agent may run on instead of its own endpoint; None keeps its own.
pub fn agent_offload_engine(app: &Arc<App>, cfg: &Value) -> Option<String> {
    if !app.part::<Lanes>().offload {
        return None;
    }
    // The local lanes that leave the main graphics card free.
    ["cpu", "igpu", "accelerator"]
        .into_iter()
        .find(|engine| cfg["engines"].get(engine).is_some())
        .map(str::to_owned)
}

/// `[sched]`, as the server started with it.
struct SchedTable(Value);

impl Part for SchedTable {
    fn build(app: &App) -> Self {
        SchedTable(toml_section(app, "sched"))
    }
}

/// `str.casefold()` for the letters that matter here: both spellings of a sharp s are one word.
fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

/// `round(value, digits)`
pub(super) fn round(value: f64, digits: i64) -> f64 {
    match usize::try_from(digits) {
        Ok(digits) => format!("{value:.*}", digits.min(330))
            .parse()
            .unwrap_or(value),
        Err(_) => {
            let unit = 10f64.powi(digits.unsigned_abs().min(400) as i32);
            (value / unit).round_ties_even() * unit
        }
    }
}

/// The turn's priority: the `score` of Python's result, the only part its callers read.
pub fn sched_priority(app: &Arc<App>, refined: Option<&Value>) -> f64 {
    let sched = app.part::<SchedTable>();
    let set = |key: &str| sched.0.get(key).filter(|value| !value.is_null());
    let whole = |key: &str, default: i64| set(key).and_then(py::int).unwrap_or(default);
    let weight = |key: &str, default: f64| set(key).and_then(py::float).unwrap_or(default);
    let listed = |key: &str, default: &[&str], word: &str| match set(key).and_then(Value::as_array)
    {
        Some(terms) => terms.iter().any(|term| fold(&py::str(term)) == word),
        None => default.contains(&word),
    };
    let turn = refined.unwrap_or(&Value::Null);
    let mode = env_set(app, "MIOS_SCHED_PRIORITY_MODE")
        .or_else(|| set("priority_mode").map(py::str_or_empty))
        .unwrap_or_default();
    // In this mode a number the model gave counts as it is.
    let by_model = fold(mode.trim()) == "model";
    let given = |key: &str| {
        let value = turn.get(key).filter(|value| !value.is_boolean())?;
        by_model.then(|| py::float(value)).flatten()
    };
    let count = |key: &str| turn[key].as_array().map_or(0, Vec::len) as f64;

    let complexity = given("complexity").unwrap_or_else(|| {
        let hints = match whole("complexity_hints_divisor", 2) {
            0 => 0.0,
            per => (count("hint_tools") / per as f64).floor(),
        };
        whole("complexity_base", 1) as f64 + count("tasks") + hints
    });
    // Written as Python's min and max treat a value that is not a number.
    let cap = whole("complexity_cap", 10) as f64;
    let complexity = if complexity < cap { complexity } else { cap };

    let mut urgency = given("urgency").unwrap_or_else(|| {
        let word = fold(&turn.get("urgency").map(py::str).unwrap_or_default());
        let level = if listed("urgency_high_terms", &["high", "urgent", "now"], &word) {
            whole("urgency_high", 9)
        } else if listed("urgency_low_terms", &["low", "background", "defer"], &word) {
            whole("urgency_low", 2)
        } else {
            whole("urgency_default", 5)
        };
        level as f64
    });
    if turn["intent"] == "dispatch" {
        let floor = whole("urgency_dispatch_floor", 8) as f64;
        if floor > urgency {
            urgency = floor;
        }
    }
    round(
        complexity * weight("score_complexity_weight", 0.4)
            + urgency * weight("score_urgency_weight", 0.6),
        whole("score_round_ndigits", 2),
    )
}

/// Which lane semaphore an agent's calls share.
pub fn lane_sem_key(app: &Arc<App>, cfg: &Value) -> String {
    let named = |key: &str| {
        let text = cfg.get(key).map(py::str).unwrap_or_default();
        Some(text.trim().to_lowercase()).filter(|text| !text.is_empty())
    };
    // An engine or node of its own; the general lanes are shared by the local hardware.
    let general = ["cpu", "gpu", "igpu", "accelerator", "mobile"];
    named("sub_lane")
        .or_else(|| named("lane").filter(|lane| !general.contains(&lane.as_str())))
        .unwrap_or_else(|| agentreg::agent_lane(app, cfg))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use futures_util::future::join_all;
    use std::{
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
        time::Duration,
    };

    /// A table of `cell | cell` lines.
    pub(crate) fn rows<const N: usize>(table: &str) -> Vec<[&str; N]> {
        let cells = |line| str::split(line, '|').map(str::trim).collect::<Vec<_>>();
        let row = |line| cells(line).try_into().unwrap();
        table.trim().lines().map(row).collect()
    }

    fn idle(label: &str, gate: &PriorityGate) {
        let free = json!({"cap": gate.cap, "available": gate.cap, "in_flight": 0, "queued": 0, "head_priority": null});
        assert_eq!(gate.stats(), free, "{label}");
        assert!(gate.queue().tenants.is_empty(), "{label}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_gate_serves_in_order_and_loses_no_permit() {
        // Label, permits, starvation, tenant limit, tenants that hold the permits (the last gives up first),
        // waiters with priority and tenant, order of service, priority of the first. "-" is no tenant.
        let cases = "
            one more than the permits            | 2 | 0   | 0 | - - | third 5 -                          | third              | 5
            highest, then oldest, no limits      | 1 | 0   | 0 | a   | low 2 a, high 8 a, lo 2 a, hi 8 a  | high hi low lo     | 8
            who waited long enough goes first    | 1 | 0.1 | 0 | -   | low 2 -, high 9 -                  | low high           | 2
            a tenant at its limit lets others by | 2 | 0   | 1 | a c | a 9 a, b 2 b                       | b a                | 2
            alone, it is served all the same     | 2 | 0   | 1 | a c | a 9 a                              | a                  | 9
            no tenant, no limit                  | 1 | 0   | 1 | -   | low 2 -, high 8 -                  | high low           | 8
            no tenant is not itself a tenant     | 1 | 0   | 1 | -   | b 2 b, none 9 -                    | none b             | 9";
        let owner = |tenant: &str| Some(tenant.to_owned()).filter(|tenant| tenant != "-");
        for [label, permits, starvation, limit, holders, waiters, order, head] in rows(cases) {
            let permits: i64 = permits.parse().unwrap();
            let starvation_s: f64 = starvation.parse().unwrap();
            let gate = PriorityGate::new(permits, starvation_s, limit.parse().unwrap());
            let gate = Arc::new(gate);
            let mut held = Vec::new();
            for tenant in holders.split(' ') {
                held.push(gate.acquire(5.0, owner(tenant)).await);
            }
            let served = Arc::new(Mutex::new(Vec::new()));
            let mut tasks = Vec::new();
            for waiter in waiters.split(", ") {
                let [name, priority, tenant] =
                    rows(&waiter.replace(' ', "|"))[0].map(str::to_owned);
                let mut permit = gate.acquire(priority.parse().unwrap(), owner(&tenant));
                assert!(futures_util::poll!(&mut permit).is_pending(), "{label}");
                let served = served.clone();
                tasks.push(tokio::spawn(async move {
                    let _permit = permit.await;
                    served.lock().unwrap().push(name);
                }));
                if starvation_s > 0.0 && tasks.len() == 1 {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
            }
            let full = json!({"cap": permits, "available": 0, "in_flight": permits,
                "queued": tasks.len(), "head_priority": head.parse::<f64>().unwrap()});
            assert_eq!(gate.stats(), full, "{label}");
            held.pop();
            let all = tokio::time::timeout(Duration::from_secs(10), join_all(tasks)).await;
            assert!(all.is_ok(), "{label}: a waiter was never served");
            assert_eq!(served.lock().unwrap().join(" "), order, "{label}");
            drop(held);
            idle(label, &gate);
        }

        let gate = Arc::new(PriorityGate::new(1, 0.0, 1));
        let tenant = || Some("a".to_owned());
        let held = gate.acquire(5.0, tenant()).await;
        let mut queued = gate.acquire(5.0, tenant());
        assert!(futures_util::poll!(&mut queued).is_pending());
        assert_eq!(gate.stats()["queued"], 1);
        drop(queued);
        assert_eq!(gate.stats()["queued"], 0, "given up while queued");
        let mut granted = gate.acquire(5.0, tenant());
        assert!(futures_util::poll!(&mut granted).is_pending());
        drop(held);
        assert_eq!(gate.stats()["in_flight"], 1);
        drop(granted);
        idle("given up after the grant", &gate);

        struct Running(Arc<AtomicUsize>);
        impl Drop for Running {
            fn drop(&mut self) {
                self.0.fetch_sub(1, SeqCst);
            }
        }
        let gate = Arc::new(PriorityGate::new(3, 0.002, 2));
        let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let tasks = (0..200u64).map(|i| {
            let (gate, now, most) = (gate.clone(), now.clone(), most.clone());
            tokio::spawn(async move {
                let work = async {
                    let tenant = Some((i % 4).to_string());
                    let _permit = gate.acquire((i % 9) as f64, tenant).await;
                    most.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
                    let _running = Running(now);
                    tokio::time::sleep(Duration::from_micros(300)).await;
                };
                // Every third one gives up at some point, queued or running.
                let hasty = i % 3 == 0;
                let patience = Duration::from_millis(if hasty { i / 10 } else { 20_000 });
                let done = tokio::time::timeout(patience, work).await;
                assert!(done.is_ok() || hasty, "{i} was never served");
            })
        });
        for task in join_all(tasks).await {
            task.unwrap();
        }
        assert_eq!(most.load(SeqCst), 3);
        idle("under load", &gate);
    }

    #[test]
    fn lanes_and_scores_follow_the_settings() {
        let text = "[dispatch]\nglobal_concurrency = 16\npriority_starvation_ms = 4000\n\
                    [admission]\ntenant_quota_enable = true\ntenant_max_concurrency = 3";
        let env = [
            ("MIOS_GLOBAL_CONCURRENCY", "0"),
            ("MIOS_PRIORITY_STARVATION_MS", "250"),
            ("MIOS_TENANT_QUOTA_ENABLE", "off"),
        ];
        let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
        for (label, text, env, want) in [
            ("defaults", "", &[][..], (cpus.max(12) - 4, 4.0, 0)),
            ("table", text, &[], (16, 4.0, 3)),
            ("environment", text, &env, (1, 0.25, 0)),
        ] {
            let gate = App::for_test(text, env).part::<PriorityGate>();
            let got = (gate.cap, gate.starvation_s, gate.tenant_cap);
            assert_eq!(got, want, "{label}");
        }

        let plain = App::for_test("", &[]);
        let own = App::for_test(
            "[dispatch]\nlane_tool_cap = \"igpu:12,mobile:12\"\ndefault_tool_cap = 16",
            &[
                ("MIOS_DISPATCH_OFFLOAD_CPU", "yes"),
                ("MIOS_SLOW_LANE_TOOL_CAP", ""),
            ],
        );
        let no_slow = App::for_test("[dispatch]\nslow_lane_tool_cap = 0", &[]);
        for (label, app, caps) in [
            ("plain", &plain, [15, 15, 12, 24]),
            ("own", &own, [12, 12, 12, 16]),
            ("no slow", &no_slow, [15, 15, 24, 24]),
        ] {
            let got = ["  IGPU ", "mobile", "cpu", "gpu"].map(|lane| lane_tool_cap(app, lane));
            assert_eq!(got, caps, "{label}");
        }
        for (cfg, engine) in [
            (
                json!({"engines": {"accelerator": {}, "igpu": {}}}),
                Some("igpu"),
            ),
            (json!({"engines": {"igpu": {}, "cpu": {}}}), Some("cpu")),
            (json!({"engines": {"gpu": {}}}), None),
            (json!({"engines": null}), None),
            (json!({}), None),
        ] {
            assert_eq!(agent_offload_engine(&own, &cfg).as_deref(), engine, "{cfg}");
            assert_eq!(agent_offload_engine(&plain, &cfg), None, "off: {cfg}");
        }
        for (cfg, key) in [
            (json!({"sub_lane": " GPU0", "lane": "gpu"}), "gpu0"),
            (json!({"sub_lane": "", "lane": "Node-7"}), "node-7"),
            // These two are left to `agent_lane`.
            (
                json!({"lane": "GPU", "endpoint": "http://h:8500/v1"}),
                "gpu",
            ),
            (json!({"endpoint": "http://h:8500/v1"}), "igpu"),
        ] {
            assert_eq!(lane_sem_key(&plain, &cfg), key, "{cfg}");
        }

        for (text, env, want) in [
            ("", None, 1.0),
            ("[dispatch]\nautonomous_priority = 2", None, 2.0),
            ("", Some("3.5"), 3.5),
            ("", Some(" High"), 9.0),
            ("", Some("normal"), 5.0),
            ("", Some("medium"), 5.0),
            ("", Some("bogus"), 1.0),
        ] {
            let env = env.map(|word| ("MIOS_AUTONOMOUS_PRIORITY", word));
            let app = App::for_test(text, env.as_slice());
            assert_eq!(resolve_autonomous_priority(&app), want, "{text} {env:?}");
        }

        assert_eq!(sched_priority(&plain, None), 3.4);
        let own = r#"
            [sched]
            urgency_high = 7
            urgency_low = 3
            urgency_default = 4
            urgency_dispatch_floor = "6"
            urgency_high_terms = ["zzstra\u00dfe"]
            urgency_low_terms = ["zzdefer"]
            complexity_base = 2
            complexity_hints_divisor = 1
            complexity_cap = 5
            score_complexity_weight = 0.5
            score_urgency_weight = 0.333
            score_round_ndigits = 1
        "#;
        let model = [("MIOS_SCHED_PRIORITY_MODE", " Model ")];
        for (text, env, cases) in [
            (
                "",
                &[][..],
                r#"
                null                                                | 3.4
                {"urgency": "HIGH"}                                 | 5.8
                {"urgency": "urgent"}                               | 5.8
                {"urgency": "defer"}                                | 1.6
                {"urgency": "low"}                                  | 1.6
                {"urgency": "background"}                           | 1.6
                {"intent": "dispatch"}                              | 5.2
                {"tasks": [1, 2, 3], "hint_tools": [1, 2, 3, 4]}    | 5.4
                {"tasks": [1, 2, 3], "hint_tools": [1, 2, 3, 4, 5]} | 5.4
                {"tasks": [0,0,0,0,0,0,0,0,0,0,0,0], "urgency": "now"} | 9.4
                {"urgency": 8}                                      | 3.4
                {"tasks": "x", "urgency": null}                     | 3.4"#,
            ),
            (
                own,
                &[],
                r#"
                {"urgency": "ZZSTRASSE"}                      | 3.3
                {"urgency": "zzdefer"}                        | 2.0
                {"urgency": "high"}                           | 2.3
                {"tasks": [1, 2, 3], "hint_tools": [1, 2]}    | 3.8
                {"intent": "dispatch"}                        | 3.0"#,
            ),
            (
                "[sched]\nscore_complexity_weight = 0.125\nscore_round_ndigits = 3",
                &[],
                "null | 3.125",
            ),
            (
                "",
                &model,
                r#"
                {"urgency": 8, "complexity": 4}          | 6.4
                {"urgency": "9"}                         | 5.8
                {"urgency": "nonnumeric"}                | 3.4
                {"urgency": " 7.25 ", "complexity": 20}  | 8.35
                {"urgency": true, "complexity": 2.5}     | 4.0
                {"urgency": "low", "intent": "dispatch"} | 5.2
                {"urgency": 9.5, "intent": "dispatch"}   | 6.1"#,
            ),
        ] {
            let app = App::for_test(text, env);
            for [turn, want] in rows(cases) {
                let turn: Value = serde_json::from_str(turn).unwrap();
                let score = sched_priority(&app, Some(&turn));
                assert_eq!(score, want.parse::<f64>().unwrap(), "{env:?} {turn}");
            }
        }
    }
}
