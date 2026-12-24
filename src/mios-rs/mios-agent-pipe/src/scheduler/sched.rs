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
fn round(value: f64, digits: i64) -> f64 {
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
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
        time::Duration,
    };

    type Order = Arc<Mutex<Vec<&'static str>>>;

    /// A waiter that notes its label once served, then keeps its permit for `hold_ms`.
    async fn wait(
        gate: &Arc<PriorityGate>,
        order: &Order,
        label: &'static str,
        priority: f64,
        tenant: Option<&str>,
        hold_ms: u64,
    ) -> tokio::task::JoinHandle<()> {
        let (gate_, order) = (gate.clone(), order.clone());
        let tenant = tenant.map(str::to_owned);
        let queued = gate.stats()["queued"].as_u64().unwrap();
        let task = tokio::spawn(async move {
            let _permit = gate_.acquire(priority, tenant).await;
            order.lock().unwrap().push(label);
            tokio::time::sleep(Duration::from_millis(hold_ms)).await;
        });
        while gate.stats()["queued"].as_u64() == Some(queued) {
            tokio::task::yield_now().await;
        }
        task
    }

    fn idle(gate: &PriorityGate) {
        let stats = gate.stats();
        assert_eq!(
            (&stats["queued"], &stats["in_flight"]),
            (&json!(0), &json!(0))
        );
        assert!(gate.queue().tenants.is_empty());
    }

    #[tokio::test]
    async fn the_highest_priority_goes_first_then_the_oldest() {
        let gate = Arc::new(PriorityGate::new(1, 0.0, 0));
        let held = gate.acquire(5.0, Some("a".into())).await;
        let order = Order::default();
        let mut tasks = Vec::new();
        for (label, priority) in [("low", 2.0), ("high", 8.0), ("low2", 2.0), ("high2", 8.0)] {
            tasks.push(wait(&gate, &order, label, priority, Some("a"), 0).await);
        }
        assert_eq!(
            gate.stats(),
            json!({"cap": 1, "available": 0, "in_flight": 1, "queued": 4, "head_priority": 8.0})
        );
        drop(held);
        futures_util::future::join_all(tasks).await;
        assert_eq!(*order.lock().unwrap(), ["high", "high2", "low", "low2"]);
        assert_eq!(gate.head_priority(), None);
        idle(&gate);
    }

    #[tokio::test]
    async fn a_waiter_that_is_old_enough_goes_first() {
        let gate = Arc::new(PriorityGate::new(1, 0.1, 0));
        let held = gate.acquire(5.0, None).await;
        let order = Order::default();
        let low = wait(&gate, &order, "low", 2.0, None, 0).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        let high = wait(&gate, &order, "high", 9.0, None, 0).await;
        assert_eq!(gate.head_priority(), Some(2.0));
        drop(held);
        let _ = tokio::join!(low, high);
        assert_eq!(*order.lock().unwrap(), ["low", "high"]);
    }

    #[tokio::test]
    async fn a_tenant_at_its_limit_waits_only_for_others() {
        let gate = Arc::new(PriorityGate::new(2, 0.0, 1));
        let first = gate.acquire(5.0, Some("a".into())).await;
        let other = gate.acquire(5.0, Some("c".into())).await;
        let order = Order::default();
        let a = wait(&gate, &order, "a", 9.0, Some("a"), 0).await;
        let b = wait(&gate, &order, "b", 2.0, Some("b"), 30).await;
        drop(other);
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(*order.lock().unwrap(), ["b"]);
        // Alone in the queue, it is served in spite of its limit.
        let _ = tokio::join!(a, b);
        assert_eq!(*order.lock().unwrap(), ["b", "a"]);
        drop(first);
        idle(&gate);
    }

    #[tokio::test]
    async fn giving_up_loses_no_permit_before_or_after_the_grant() {
        let gate = Arc::new(PriorityGate::new(1, 0.0, 1));
        let tenant = || Some("a".to_owned());
        let held = gate.acquire(5.0, tenant()).await;
        let mut queued = gate.acquire(5.0, tenant());
        assert!(futures_util::poll!(&mut queued).is_pending());
        drop(queued);
        assert_eq!(gate.stats()["queued"], 0);
        let mut granted = gate.acquire(5.0, tenant());
        assert!(futures_util::poll!(&mut granted).is_pending());
        drop(held);
        assert_eq!(gate.stats()["in_flight"], 1);
        drop(granted);
        idle(&gate);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_limit_holds_under_load() {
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
                let patience = if i % 3 == 0 { i / 10 } else { 20_000 };
                let _ = tokio::time::timeout(Duration::from_millis(patience), work).await;
            })
        });
        for task in futures_util::future::join_all(tasks).await {
            task.unwrap();
        }
        assert_eq!(most.load(SeqCst), 3);
        idle(&gate);
    }

    #[test]
    fn the_gate_takes_its_limits_from_the_configuration() {
        let text = "[dispatch]\nglobal_concurrency = 16\npriority_starvation_ms = 4000\n\
                    [admission]\ntenant_quota_enable = true\ntenant_max_concurrency = 3";
        let of = |env: &[(&str, &str)]| {
            let gate = App::for_test(text, env).part::<PriorityGate>();
            (gate.cap, gate.starvation_s, gate.tenant_cap)
        };
        assert_eq!(of(&[]), (16, 4.0, 3));
        let env = [
            ("MIOS_GLOBAL_CONCURRENCY", "0"),
            ("MIOS_PRIORITY_STARVATION_MS", "250"),
            ("MIOS_TENANT_QUOTA_ENABLE", "off"),
        ];
        assert_eq!(of(&env), (1, 0.25, 0));
    }

    #[test]
    fn lanes_follow_the_settings() {
        let app = App::for_test(
            "[dispatch]\nlane_tool_cap = \"igpu:12,mobile:12\"\ndefault_tool_cap = 16",
            &[
                ("MIOS_DISPATCH_OFFLOAD_CPU", "yes"),
                ("MIOS_SLOW_LANE_TOOL_CAP", ""),
            ],
        );
        let caps = [" IGPU ", "cpu", "gpu"].map(|lane| lane_tool_cap(&app, lane));
        assert_eq!(caps, [12, 12, 16]);
        let engine = |cfg: Value| agent_offload_engine(&app, &cfg);
        assert_eq!(
            engine(json!({"engines": {"accelerator": {}, "igpu": {}}})).as_deref(),
            Some("igpu")
        );
        assert_eq!(engine(json!({"engines": {"gpu": {}}})), None);
        assert_eq!(engine(json!({"engines": null})), None);
        assert_eq!(
            lane_sem_key(&app, &json!({"sub_lane": " GPU0", "lane": "gpu"})),
            "gpu0"
        );
        assert_eq!(
            lane_sem_key(&app, &json!({"sub_lane": "", "lane": "Node-7"})),
            "node-7"
        );

        let plain = App::for_test("[dispatch]\nslow_lane_tool_cap = 0", &[]);
        assert_eq!(
            ["mobile", "cpu"].map(|lane| lane_tool_cap(&plain, lane)),
            [15, 24]
        );
        assert_eq!(
            agent_offload_engine(&plain, &json!({"engines": {"cpu": {}}})),
            None
        );
    }

    #[test]
    fn the_autonomous_priority_is_a_number_or_a_word() {
        let of = |text: &str, env: &[(&str, &str)]| {
            resolve_autonomous_priority(&App::for_test(text, env))
        };
        assert_eq!(of("", &[]), 1.0);
        assert_eq!(of("[dispatch]\nautonomous_priority = 2", &[]), 2.0);
        for (word, want) in [
            ("3.5", 3.5),
            (" High", 9.0),
            ("medium", 5.0),
            ("bogus", 1.0),
        ] {
            assert_eq!(
                of("", &[("MIOS_AUTONOMOUS_PRIORITY", word)]),
                want,
                "{word}"
            );
        }
    }

    #[test]
    fn scores_are_the_python_ones() {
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
                &[] as &[(&str, &str)],
                &[
                    (r#"null"#, 3.4),
                    (r#"{"urgency": "HIGH"}"#, 5.8),
                    (r#"{"urgency": "defer"}"#, 1.6),
                    (r#"{"intent": "dispatch"}"#, 5.2),
                    (
                        r#"{"tasks": [1, 2, 3], "hint_tools": [1, 2, 3, 4, 5]}"#,
                        5.4,
                    ),
                    (
                        r#"{"tasks": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "urgency": "now"}"#,
                        9.4,
                    ),
                    (r#"{"urgency": 8}"#, 3.4),
                    (r#"{"tasks": "x", "urgency": null}"#, 3.4),
                ] as &[(&str, f64)],
            ),
            (
                own,
                &[] as &[(&str, &str)],
                &[
                    (r#"{"urgency": "ZZSTRASSE"}"#, 3.3),
                    (r#"{"urgency": "zzdefer"}"#, 2.0),
                    (r#"{"urgency": "high"}"#, 2.3),
                    (r#"{"tasks": [1, 2, 3], "hint_tools": [1, 2]}"#, 3.8),
                    (r#"{"intent": "dispatch"}"#, 3.0),
                ] as &[(&str, f64)],
            ),
            (
                "",
                &model as &[(&str, &str)],
                &[
                    (r#"{"urgency": 8, "complexity": 4}"#, 6.4),
                    (r#"{"urgency": "9"}"#, 5.8),
                    (r#"{"urgency": " 7.25 ", "complexity": 20}"#, 8.35),
                    (r#"{"urgency": true, "complexity": 2.5}"#, 4.0),
                    (r#"{"urgency": "low", "intent": "dispatch"}"#, 5.2),
                    (r#"{"urgency": 9.5, "intent": "dispatch"}"#, 6.1),
                ] as &[(&str, f64)],
            ),
        ] {
            let app = App::for_test(text, env);
            for (refined, want) in cases {
                let refined: Value = serde_json::from_str(refined).unwrap();
                assert_eq!(sched_priority(&app, Some(&refined)), *want, "{refined}");
            }
        }
        assert_eq!(sched_priority(&App::for_test("", &[]), None), 3.4);
    }
}
