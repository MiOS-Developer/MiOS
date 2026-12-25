// AI-hint: Serves the public health routes: per-agent endpoint probes with failover chains, live scheduler state, and the capability rollup.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/clusterhealth.py, usr/lib/mios/agent-pipe/server.py
use crate::{
    access::{authn::probe_auth_headers, policy::Policy, secset},
    app::{App, Part},
    db, http,
    identity::principal::{passport_kid, passport_load_priv},
    kernel::{
        config::{cfg_num, dispatch_num, env_set, env_str, is_on, toml_section, Config},
        kernel::managers,
    },
    memory::memory::PROVIDER,
    native_sharing,
    observability::{cost::CostLedger, trace::Tracer},
    psi::PsiSampler,
    py,
    routing::{
        agent_call::KvResident,
        agentreg::{agent_lane, AgentRegistry, Registry},
        council_diversity::bypassed_pct,
        dci::{dci_personas, Dci, DCI_ACTS},
        dispatcher,
        endpoints::EndpointHints,
        lanes_resolver::lane_resolver_current,
        toolconflict::ConflictGate,
        verbcatalog::{catalog_divergences, VerbCatalog},
    },
    scheduler::{
        preempt::PreemptScheduler,
        sched::PriorityGate,
        slo,
        vram::{host_stats_cached, over_global_ceiling},
    },
    server::enrich::AllowlistHosts,
    vram_scheduler::lane_sems,
};
use axum::{extract::State, routing::get, Json};
use futures_util::future::join_all;
use mios_runtime::shared::mios_db_config;
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

/// The service's version, as the FastAPI application declared it.
const VERSION: &str = "0.2.0";
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The verbs that always need high privilege; `[security]` can only add to them.
const HIGH_PRIVILEGE_CURATED: [&str; 29] = [
    "service_restart",
    "container_restart",
    "pc_type",
    "pc_key",
    "pc_click",
    "text_create",
    "text_str_replace",
    "text_insert",
    "powershell_run",
    "minimize_window",
    "maximize_window",
    "restore_window",
    "resize_window",
    "position_window",
    "winget_install",
    "winget_upgrade",
    "winget_uninstall",
    "flatpak_install",
    "flatpak_upgrade",
    "flatpak_uninstall",
    "pkg",
    "window_op",
    "windows_input",
    "linux_input",
    "file_edit",
    "memory",
    "run_code",
    "agent_route",
    "document",
];
const TAINT_BUILTIN: [&str; 4] = ["web_search", "web_extract", "crawl", "web_scrape"];

/// GET /v1/cluster/health, /v1/scheduler and /health. The first and last include the `psi` block
/// that server.py adds by wrapping this module's functions.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/v1/cluster/health", get(cluster_health))
        .route("/v1/scheduler", get(scheduler_state))
        .route("/health", get(health))
}

// ---- settings shown --------------------------------------------------------------------------

/// The settings the routes report, as they were when first asked for: the blocks that need only the
/// environment and mios.toml.
struct Shown {
    agent_concurrency: i64,
    admission: Value,
    priority_gate: Value,
    kv_paging: bool,
    kv_fork: Value,
    knowledge_eviction: Value,
    preempt: Value,
    batch: Value,
    smartroute: Value,
    slo_shed: bool,
    cost: Value,
    budget_usd: f64,
    kernel_route: bool,
    skills: Value,
    passport: Value,
    passport_on: bool,
    verify_on_read: bool,
    launcher_sock: String,
    db_url: String,
}

/// The variable, else `table[key]`, else `default`, in lower case.
fn untrimmed(app: &App, table: &Value, env: &str, key: &str, default: &str) -> String {
    env_set(app, env)
        .unwrap_or_else(|| table.get(key).map_or_else(|| default.to_owned(), py::str))
        .to_lowercase()
}

fn word(app: &App, table: &Value, env: &str, key: &str, default: &str) -> String {
    untrimmed(app, table, env, key, default).trim().to_owned()
}

fn is_off(word: &str) -> bool {
    matches!(word, "false" | "0" | "no" | "off")
}

fn is_yes(word: &str) -> bool {
    matches!(word, "1" | "true" | "yes")
}

impl Part for Shown {
    fn build(app: &App) -> Self {
        let dispatch = &app.part::<Config>().dispatch;
        let knowledge = toml_section(app, "knowledge");
        let cost = toml_section(app, "cost");
        let yes = |table: &Value, env: &str, key: &str, default: &str| {
            is_yes(&word(app, table, env, key, default))
        };
        // On for any word that does not say off.
        let on = |table: &Value, env: &str, key: &str| {
            let word = word(app, table, env, key, "false");
            !word.is_empty() && !is_off(&word)
        };
        let evict = |env: &str, key: &str, default: i64| -> i64 {
            cfg_num(app, &knowledge, env, key, default)
        };
        let env_int = |key: &str, default: i64| {
            py::int(&Value::String(env_str(app, key, ""))).unwrap_or(default)
        };
        let env_float = |key: &str, default: f64| {
            py::float(&Value::String(env_str(app, key, ""))).unwrap_or(default)
        };
        let env_on = |key: &str| !matches!(word_of(app, key).as_str(), "false" | "0" | "no");
        let cores = std::thread::available_parallelism().map_or(4, usize::from);
        let kv_paging = !is_off(&word(
            app,
            dispatch,
            "MIOS_KV_PAGING",
            "kv_paging_enable",
            "true",
        ));
        let budget_usd = py::float(&cost["budget_usd"]).unwrap_or(0.0);
        Shown {
            agent_concurrency: dispatch_num(app, "MIOS_AGENT_CONCURRENCY", "agent_concurrency", 3),
            admission: json!({
                "enabled": is_yes(&untrimmed(
                    app, dispatch, "MIOS_ADMIT_ENABLE", "admit_enable", "false")),
                "load_ceil": dispatch_num(
                    app, "MIOS_ADMIT_LOAD_CEIL", "admit_load_ceil", (cores.max(2) * 2) as f64),
                "mem_pct_ceil": dispatch_num(app, "MIOS_ADMIT_MEM_PCT", "admit_mem_pct", 92.0),
                "turn_priority_range": "1.6-9.4",
            }),
            priority_gate: json!({
                "enabled": yes(dispatch, "MIOS_PRIORITY_QUEUE", "priority_queue_enable", "true"),
                "starvation_s": dispatch_num(
                    app, "MIOS_PRIORITY_STARVATION_MS", "priority_starvation_ms", 4000.0) / 1000.0,
            }),
            kv_paging,
            kv_fork: json!({
                "enabled": on(dispatch, "MIOS_KV_FORK", "kv_fork_enable"),
                "paging_enabled": kv_paging,
                "slot": dispatch_num(app, "MIOS_KV_PAGING_SLOT", "kv_paging_slot", 0),
                "max_branches": dispatch_num(
                    app, "MIOS_KV_FORK_MAX_BRANCHES", "kv_fork_max_branches", 4),
            }),
            knowledge_eviction: json!({
                "enabled": yes(&knowledge, "MIOS_KNOWLEDGE_EVICT", "evict_enable", "false"),
                "dry_run": yes(&knowledge, "MIOS_KNOWLEDGE_EVICT_DRYRUN", "evict_dryrun", "false"),
                "interval_s": evict("MIOS_KNOWLEDGE_EVICT_INTERVAL_S", "evict_interval_s", 3600),
                "ttl_days": evict("MIOS_KNOWLEDGE_EVICT_TTL_DAYS", "evict_ttl_days", 90),
                "max_rows": evict("MIOS_KNOWLEDGE_EVICT_MAX_ROWS", "evict_max_rows", 50_000),
                "batch": evict("MIOS_KNOWLEDGE_EVICT_BATCH", "evict_batch", 500),
            }),
            preempt: json!({
                "enabled": on(dispatch, "MIOS_RR_ENABLE", "rr_enable"),
                "quantum_s": dispatch_num(app, "MIOS_RR_QUANTUM_S", "rr_quantum_s", 8.0),
                "slice_tokens": dispatch_num(app, "MIOS_RR_SLICE_TOKENS", "rr_slice_tokens", 512),
            }),
            batch: json!({
                "enabled": on(dispatch, "MIOS_BATCH_ENABLE", "batch_enable"),
                "interval_s": dispatch_num(app, "MIOS_BATCH_INTERVAL_S", "batch_interval_s", 0.05),
                "max_size": dispatch_num(app, "MIOS_BATCH_MAX_SIZE", "batch_max_size", 8),
            }),
            smartroute: json!({
                "enabled": is_on(&env_str(app, "MIOS_SMARTROUTE_ENABLE", "")),
                "budget": env_float("MIOS_SMARTROUTE_BUDGET", 0.0),
            }),
            slo_shed: on(dispatch, "MIOS_SLO_SHED_ENABLE", "slo_shed_enable"),
            cost: json!({
                "enabled": on(&cost, "MIOS_COST_ACCOUNTING_ENABLE", "enable"),
                "budget_usd": budget_usd,
            }),
            budget_usd,
            kernel_route: on(dispatch, "MIOS_KERNEL_ROUTE", "kernel_route"),
            skills: json!({
                "enabled": env_on("MIOS_SKILLS_ENABLE"),
                "min_length": env_int("MIOS_SKILLS_MIN_LENGTH", 2),
                "max_length": env_int("MIOS_SKILLS_MAX_LENGTH", 8),
                "min_support": env_int("MIOS_SKILLS_MIN_SUPPORT", 3),
                "window_hours": env_int("MIOS_SKILLS_WINDOW_HOURS", 168),
                "auto_promote_threshold": env_float("MIOS_SKILLS_AUTO_PROMOTE_THRESHOLD", 0.85),
            }),
            passport: json!({
                "enabled": env_on("MIOS_PASSPORT_ENABLE"),
                "algo": env_str(app, "MIOS_PASSPORT_ALGO", "ed25519"),
                "agent_name": env_str(app, "MIOS_PASSPORT_AGENT_NAME", "agent-pipe"),
                "key_dir": env_str(app, "MIOS_PASSPORT_KEY_DIR", "/var/lib/mios/agent-passports"),
            }),
            verify_on_read: is_yes(&word_of(app, "MIOS_PASSPORT_VERIFY_ON_READ")),
            passport_on: env_on("MIOS_PASSPORT_ENABLE"),
            launcher_sock: env_str(
                app,
                "MIOS_LAUNCHER_SOCK",
                "/run/mios-launcher/launcher.sock",
            ),
            db_url: db::resolve_db_url(app).unwrap_or_default(),
        }
    }
}

fn word_of(app: &App, key: &str) -> String {
    env_str(app, key, "").to_lowercase()
}

/// The verb sets in force since start, and where the high-privilege ones come from.
struct Guarded {
    high_privilege: BTreeSet<String>,
    taint: BTreeSet<String>,
}

impl Part for Guarded {
    fn build(app: &App) -> Self {
        let security = toml_section(app, "security");
        Guarded {
            high_privilege: secset::high_privilege_set(
                &HIGH_PRIVILEGE_CURATED,
                &security["firewall_high_privilege_verbs"],
            ),
            taint: secset::taint_verb_set(&TAINT_BUILTIN, &security["taint_verbs"]),
        }
    }
}

/// `{**first, **more}`
fn with(first: &Value, more: Value) -> Value {
    let mut all = first.as_object().cloned().unwrap_or_default();
    if let Value::Object(more) = more {
        all.extend(more);
    }
    Value::Object(all)
}

/// How long an answer waits for the configuration database, which may accept a connection and then say nothing.
const COMPARE_LIMIT: Duration = Duration::from_millis(500);

/// The configuration database's contents that were last compared with the files.
#[derive(Default)]
struct Compared {
    last: Mutex<Option<Arc<toml::Value>>>,
    /// Held while a comparison runs, also one that no answer waits for any more.
    turn: Arc<tokio::sync::Mutex<()>>,
}

impl Part for Compared {
    fn build(_: &App) -> Self {
        Compared::default()
    }
}

/// Settings and verbs on which the files and the configuration database were seen to differ; operators
/// wait for 0 before they let the database decide.
async fn config_divergences(app: &Arc<App>) -> usize {
    // A test's App must not reach a database that happens to run on this machine.
    if app.test_toml().is_none() {
        let compared = app.part::<Compared>();
        let turn = compared.turn.clone();
        in_turn(turn, move || compare_settings(&compared.last)).await;
    }
    mios_db_config::get_divergences() + catalog_divergences(app)
}

/// Runs `work` off the async threads, one at a time, and waits for it no longer than the limit.
async fn in_turn(turn: Arc<tokio::sync::Mutex<()>>, work: impl FnOnce() + Send + 'static) {
    let run = async {
        let turn = turn.lock_owned().await;
        let done = tokio::task::spawn_blocking(move || {
            work();
            drop(turn);
        });
        let _ = done.await;
    };
    let _ = tokio::time::timeout(COMPARE_LIMIT, run).await;
}

/// Compares every section the database holds, once for each time it was read. The verb catalog compares
/// the verbs itself.
fn compare_settings(compared: &Mutex<Option<Arc<toml::Value>>>) {
    let Some(database) = mios_db_config::load_db_config() else {
        return;
    };
    let mut last = compared.lock().unwrap_or_else(PoisonError::into_inner);
    if last
        .as_ref()
        .is_some_and(|last| Arc::ptr_eq(last, &database))
    {
        return;
    }
    let names = database.as_table().into_iter().flat_map(|t| t.keys());
    for name in names.filter(|name| *name != "verbs") {
        mios_db_config::section(name);
    }
    *last = Some(database);
}

// ---- cluster health --------------------------------------------------------------------------

struct Hop {
    name: String,
    endpoint: String,
    model: Value,
    kind: &'static str,
}

/// An agent's own endpoint, then its declared failover agents, then its processor twin.
fn failover_chain(registry: &Registry, name: &str) -> Vec<Hop> {
    let Some(cfg) = registry.get(name).filter(|cfg| py::truthy(cfg)) else {
        return Vec::new();
    };
    let hop = |name: &str, cfg: &Value, kind| Hop {
        name: name.to_owned(),
        endpoint: py::str_or_empty(&cfg["endpoint"]),
        model: cfg["model"].clone(),
        kind,
    };
    let mut chain = vec![hop(name, cfg, "primary")];
    for other in cfg["failover_agents"].as_array().into_iter().flatten() {
        let Some(other) = other.as_str() else {
            continue;
        };
        if chain.iter().any(|seen| seen.name == other) {
            continue;
        }
        if let Some(found) = registry.get(other).filter(|found| py::truthy(found)) {
            chain.push(hop(other, found, "failover"));
        }
    }
    let twin = py::str_or_empty(&cfg["cpu_endpoint"]);
    let twin = twin.trim_end_matches('/');
    if !twin.is_empty() && twin != chain[0].endpoint.trim_end_matches('/') {
        let model = [&cfg["cpu_model"], &cfg["model"]];
        chain.push(Hop {
            name: format!("{name}.cpu"),
            endpoint: twin.to_owned(),
            model: model[usize::from(!py::truthy(model[0]))].clone(),
            kind: "cpu-twin",
        });
    }
    chain
}

#[derive(Debug, Default, PartialEq)]
struct Probe {
    reachable: bool,
    models: Vec<String>,
    latency_ms: i64,
}

/// Ask `endpoint` for its `/models`. Any answer below 500 counts as up, unless its body is JSON of
/// another shape than a model list.
async fn probe(endpoint: &str, headers: Vec<(String, String)>, verify_tls: bool) -> Probe {
    let started = std::time::Instant::now();
    let answer = async {
        let request = http::get(format!("{endpoint}/models"))
            .headers(headers)
            .timeout(PROBE_TIMEOUT.as_secs_f64())
            .verify(verify_tls);
        // `send` allows the connect limit and the read limit together: twice as long for a hung peer.
        let sent = tokio::time::timeout(PROBE_TIMEOUT, request.send()).await;
        let reply = sent.ok()?.ok()?;
        let status = reply.status;
        let body = reply.bytes().await.ok()?;
        if status >= 500 {
            return None;
        }
        model_ids(&serde_json::from_slice(&body).unwrap_or_default())
    }
    .await;
    Probe {
        reachable: answer.is_some(),
        models: answer.unwrap_or_default(),
        latency_ms: started.elapsed().as_millis() as i64,
    }
}

fn model_ids(body: &Value) -> Option<Vec<String>> {
    if !py::truthy(body) {
        return Some(Vec::new());
    }
    match body.as_object()?.get("data").unwrap_or(&Value::Null) {
        Value::Array(rows) => Some(
            rows.iter()
                .map(|row| &row["id"])
                .filter(|id| py::truthy(id))
                .map(py::str)
                .collect(),
        ),
        Value::Bool(true) => None,
        Value::Number(n) if n.as_f64() != Some(0.0) => None,
        _ => Some(Vec::new()),
    }
}

/// One agent's entry in the report, from what each hop of its chain answered.
fn agent_row(name: &str, cfg: &Value, lane: &str, chain: &[Hop], probes: Vec<Probe>) -> Value {
    let up = |primary: bool| {
        chain
            .iter()
            .zip(&probes)
            .any(|(hop, probe)| (hop.kind == "primary") == primary && probe.reachable)
    };
    let (primary, fallback) = (up(true), up(false));
    let links: Vec<Value> = chain
        .iter()
        .zip(&probes)
        .map(|(hop, probe)| {
            json!({
                "name": hop.name,
                "kind": hop.kind,
                "endpoint": hop.endpoint,
                "model": hop.model,
                "reachable": probe.reachable,
                "latency_ms": probe.latency_ms,
                "live_models": probe.models.iter().take(8).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "name": name,
        "role": cfg.get("role").cloned().unwrap_or_else(|| json!("")),
        "lane": lane,
        "default": py::truthy(&cfg["default"]),
        "enabled": cfg.get("enabled").is_none_or(py::truthy),
        "health_gate": py::truthy(&cfg["health_gate"]),
        "primary_up": primary,
        "any_failover_up": fallback,
        "failover_only": fallback && !primary,
        "effective_up": primary || fallback,
        "single_point_of_failure": !fallback && links.len() == 1,
        "chain": links,
    })
}

/// The report's fields that count agents, as (before `agents`, after it).
fn council_counts(agents: &[Value]) -> (Value, Value) {
    let count = |wanted: &dyn Fn(&Value) -> bool| agents.iter().filter(|a| wanted(a)).count();
    let peer = |a: &Value| a["default"] == false && a["enabled"] == true;
    let peers_up = count(&|a| a["effective_up"] == true && peer(a));
    let mode = match peers_up {
        0 => "single-agent (no council peers up)",
        _ => "council",
    };
    let spofs: Vec<&Value> = agents
        .iter()
        .filter(|a| a["single_point_of_failure"] == true)
        .map(|a| &a["name"])
        .collect();
    (
        json!({
            "mode": mode,
            "council_peers_up": peers_up,
            "council_distinct_up": count(&|a| a["primary_up"] == true && peer(a)),
        }),
        json!({
            "agents_up": count(&|a| a["effective_up"] == true),
            "agents_total": agents.len(),
            "spofs": spofs,
        }),
    )
}

async fn cluster_health(State(app): State<Arc<App>>) -> Json<Value> {
    let config = app.part::<Config>();
    let registry = app.part::<AgentRegistry>().all();
    let mut agents = Vec::new();
    for (name, cfg) in registry.iter() {
        let chain = failover_chain(&registry, name);
        let probes = join_all(chain.iter().map(|hop| async {
            let endpoint = hop.endpoint.trim_end_matches('/');
            if endpoint.is_empty() {
                return Probe::default();
            }
            let headers = probe_auth_headers(&app, endpoint);
            probe(endpoint, headers, config.probe_verify_tls).await
        }))
        .await;
        agents.push(agent_row(name, cfg, &agent_lane(&app, cfg), &chain, probes));
    }
    let carrier = tokio::task::spawn_blocking({
        let app = app.clone();
        move || native_sharing::local_carrier(&app)
    })
    .await
    .unwrap_or_default();
    let (council, totals) = council_counts(&agents);
    let head = with(
        &json!({"object": "mios.cluster.health", "native_distributed": carrier}),
        council,
    );
    let gates = json!({
        "diversity_gate_active": config.council_diversity_gate,
        "aggregator_bypass_active": config.council_aggregator_bypass,
        "aggregator_calls_bypassed_pct": bypassed_pct(&app),
        "agents": agents,
    });
    let divergences = config_divergences(&app).await;
    let tail = json!({
        "lane_resolver": lane_resolver_current(&app).map(|resolver| resolver.snapshot()),
        "config_divergences": divergences,
        "ts": py::now() as i64,
        "psi": app.part::<PsiSampler>().get_metrics_dict(),
    });
    Json(with(&with(&with(&head, gates), totals), tail))
}

// ---- scheduler -------------------------------------------------------------------------------

/// How many calls may run on a lane at once.
fn lane_cap(app: &App, lane: &str, general: i64) -> i64 {
    let key = lane.replace('-', "_");
    let general = dispatch_num(
        app,
        "MIOS_AGENT_LANE_CONCURRENCY",
        "lane_concurrency",
        general,
    );
    dispatch_num(
        app,
        &format!("MIOS_AGENT_LANE_CONCURRENCY_{}", key.to_uppercase()),
        &format!("lane_concurrency_{key}"),
        general,
    )
    .max(1)
}

async fn scheduler_state(State(app): State<Arc<App>>) -> Json<Value> {
    let shown = app.part::<Shown>();
    let pg_primary = app.part::<Config>().pg_primary;
    let gate = app.part::<PriorityGate>().stats();
    let preempt = app.part::<PreemptScheduler>().stats();
    let tracer = app.part::<Tracer>();
    let ledger = app.part::<CostLedger>();
    let lanes: Vec<Value> = lane_sems(&app)
        .iter()
        .map(|(lane, sem)| {
            let cap = lane_cap(&app, lane, shown.agent_concurrency);
            let available = sem.available() as i64;
            json!({
                "lane": lane,
                "cap": cap,
                "in_flight": (cap - available).max(0),
                "available": available,
                "queued": sem.queued(),
            })
        })
        .collect();
    let recall = if pg_primary {
        "pgvector knowledge table (embed + HNSW cosine recall)"
    } else {
        "legacy knowledge table (embed + cosine recall)"
    };
    let verbs = app
        .part::<VerbCatalog>()
        .verbs
        .as_object()
        .map_or(0, Map::len);
    Json(json!({
        "object": "mios.scheduler",
        "model": "per-lane resource-aware concurrency (AIOS resource-need dimension) + advisory priority score",
        "lanes": lanes,
        "global_cap": shown.agent_concurrency,
        "priority_dimensions": ["complexity", "urgency", "resource_need(lane)"],
        "memory_manager_tiers": {
            "core_working": "per-conversation scratchpad (_SCRATCHPADS)",
            "recall": recall,
            "archival": "episodic SKILL.md + viking:// VFS",
        },
        "admission": with(&shown.admission, json!({
            "over_ceiling": over_global_ceiling(&app),
            "host": host_stats_cached(&app),
        })),
        "priority_gate": with(&shown.priority_gate, gate.clone()),
        "kv_fork": with(&shown.kv_fork, json!({
            "resident_slots": app.part::<KvResident>().slots(),
        })),
        "knowledge_eviction": shown.knowledge_eviction,
        "tool_conflict": app.part::<ConflictGate>().stats(),
        "trace": with(&tracer.stats(), json!({"recent": tracer.recent(10)})),
        "preempt": with(&shown.preempt, preempt.clone()),
        "batch": with(&shown.batch, json!({
            "native_bypass_hints": app.part::<EndpointHints>().batch_native,
        })),
        "smartroute": shown.smartroute,
        "slo": {
            "shed_enable": shown.slo_shed,
            "classes": [slo::BEST_EFFORT, slo::INTERACTIVE],
            "model": "EDF least-deadline-first + fail-closed best_effort shed",
        },
        "cost": with(
            &with(&shown.cost, json!({"over_budget": ledger.over_budget(shown.budget_usd)})),
            ledger.snapshot(),
        ),
        "kernel": {
            "managers": managers(),
            "manager_detail": {
                "scheduler": gate,
                "preempt": preempt,
                "memory": {"provider": PROVIDER, "pg_primary": pg_primary},
                "context": {"kv_paging": shown.kv_paging},
                "tools": {"verbs": verbs},
                "access": {"pdp": true, "tiers": app.part::<Policy>().permission_tiers},
            },
            "modes": dispatcher::modes(),
            "shadow_route": shown.kernel_route,
            "stage": "2b (live kernel; all traffic routed through dispatcher)",
        },
        "ts": py::now() as i64,
    }))
}

// ---- capabilities ----------------------------------------------------------------------------

fn agent_entries(registry: &Registry) -> Value {
    let entry = |cfg: &Value| {
        ["endpoint", "model", "role", "default", "strengths"]
            .iter()
            .map(|key| (key.to_string(), cfg[key].clone()))
            .collect::<Value>()
    };
    registry
        .iter()
        .map(|(name, cfg)| (name.clone(), entry(cfg)))
        .collect()
}

async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    let divergences = config_divergences(&app).await;
    let shown = app.part::<Shown>();
    let config = app.part::<Config>();
    let dci = app.part::<Dci>();
    let guarded = app.part::<Guarded>();
    let psi = app.part::<PsiSampler>();
    let sample = psi.latest_metrics();
    let personas: Vec<&str> = dci_personas().iter().map(|(name, _)| *name).collect();
    Json(json!({
        "status": "ok",
        "version": VERSION,
        "backend": config.backend,
        "backend_model": config.backend_model,
        "config_divergences": divergences,
        "router": {
            "enabled": config.router_enabled,
            "model": config.router_model,
            "endpoint": config.router_endpoint,
        },
        "planner": {
            "enabled": config.planner_enabled,
            "model": config.planner_model,
            "endpoint": config.planner_endpoint,
            "max_nodes": config.planner_max_nodes,
            "reflexion_cap": config.planner_reflexion_cap,
        },
        "dci": {
            "enabled": dci.enabled,
            "model": dci.model,
            "endpoint": dci.endpoint,
            "act_count": DCI_ACTS.len(),
            "flow": {
                "enabled": dci.flow_enabled,
                "r_max": dci.flow_r_max,
                "personas": personas,
                "auto_trigger_conf": dci.flow_trigger_conf,
            },
        },
        "security": {
            "allowlist_hosts": app.part::<AllowlistHosts>().0,
            "high_privilege_verbs": guarded.high_privilege,
            "high_privilege_provenance": secset::provenance(
                &HIGH_PRIVILEGE_CURATED,
                &toml_section(&app, "security")["firewall_high_privilege_verbs"],
            ),
            "taint_verbs": guarded.taint,
        },
        "skills": shown.skills,
        "passport": with(&shown.passport, json!({
            "private_key_present": passport_load_priv(&app).is_some(),
            "kid": shown.passport_on.then(|| passport_kid(&app)),
            "verify_on_read": shown.verify_on_read,
        })),
        "refine": {
            "enabled": config.refine_enabled,
            "model": config.refine_model,
            "endpoint": config.refine_endpoint,
            "bypass_chars": config.refine_bypass_chars,
        },
        "polish": {
            "enabled": config.polish_enabled,
            "model": config.polish_model,
            "endpoint": config.polish_endpoint,
        },
        "agents": agent_entries(&app.part::<AgentRegistry>().all()),
        "broker_sock": shown.launcher_sock,
        "broker_present": Path::new(&shown.launcher_sock).exists(),
        "db_url": shown.db_url,
        "port": config.port,
        "psi": {
            "available": psi.available(),
            "level": psi.current_level(),
            "highest_resource": sample.highest_resource,
            "highest_avg10": (sample.highest_avg10 * 100.0).round() / 100.0,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;

    fn registry(rows: Value) -> Registry {
        rows.as_object().unwrap().clone()
    }

    #[test]
    fn a_chain_lists_failovers_once_and_a_separate_processor_twin() {
        let agents = registry(json!({
            "a0": {"endpoint": "http://h0/v1", "model": "m0", "cpu_endpoint": "http://h0cpu/",
                   "cpu_model": "m0cpu", "failover_agents": ["a1", "a0", "ghost", "a1"]},
            "a1": {"endpoint": "http://h1/v1", "model": "m1"},
            "a2": {"endpoint": "http://h2/", "model": "m2", "cpu_endpoint": "http://h2"},
            "a3": {"model": "m3", "cpu_endpoint": "http://h3"},
            "empty": {},
        }));
        let chain = |name: &str| -> Vec<Value> {
            failover_chain(&agents, name)
                .iter()
                .map(|hop| json!([hop.name, hop.kind, hop.endpoint, hop.model]))
                .collect()
        };
        assert_eq!(
            chain("a0"),
            [
                json!(["a0", "primary", "http://h0/v1", "m0"]),
                json!(["a1", "failover", "http://h1/v1", "m1"]),
                json!(["a0.cpu", "cpu-twin", "http://h0cpu", "m0cpu"]),
            ]
        );
        assert_eq!(chain("a2"), [json!(["a2", "primary", "http://h2/", "m2"])]);
        assert_eq!(
            chain("a3"),
            [
                json!(["a3", "primary", "", "m3"]),
                json!(["a3.cpu", "cpu-twin", "http://h3", "m3"]),
            ]
        );
        assert!(chain("empty").is_empty() && chain("ghost").is_empty());
    }

    /// A server with one `/models` per kind of reply; `/ok` wants the bearer token.
    async fn models_server() -> String {
        let fixed =
            |status: StatusCode, body: &'static str| get(move || async move { (status, body) });
        let app = axum::Router::new()
            .route(
                "/ok/models",
                get(|headers: axum::http::HeaderMap| async move {
                    match headers.get("authorization").map(|v| v.as_bytes()) {
                        Some(b"Bearer t") => {
                            r#"{"data": [{"id": "m1"}, {"id": 2}, {"id": ""}, "x", {}]}"#
                        }
                        _ => r#"{"error": "unauthorized"}"#,
                    }
                }),
            )
            .route("/refused/models", fixed(StatusCode::UNAUTHORIZED, "no"))
            .route("/list/models", fixed(StatusCode::OK, "[1]"))
            .route("/broken/models", fixed(StatusCode::BAD_GATEWAY, "{}"));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        at
    }

    #[tokio::test]
    async fn a_probe_tells_up_from_down() {
        let at = models_server().await;
        let ask = |path: &str| {
            let endpoint = format!("{at}/{path}");
            async move {
                let token = vec![("Authorization".to_owned(), "Bearer t".to_owned())];
                let probe = probe(&endpoint, token, true).await;
                (probe.reachable, probe.models)
            }
        };
        assert_eq!(ask("ok").await, (true, vec!["m1".into(), "2".into()]));
        assert_eq!(ask("refused").await, (true, vec![]));
        assert_eq!(ask("absent").await, (true, vec![]));
        assert_eq!(ask("list").await, (false, vec![]));
        assert_eq!(ask("broken").await, (false, vec![]));
        assert!(!probe("http://127.0.0.1:1", vec![], true).await.reachable);
    }

    #[test]
    fn the_report_counts_peers_and_single_points_of_failure() {
        let agents = registry(json!({
            "main": {"role": "gateway", "default": true, "endpoint": "http://a", "model": "m"},
            "peer": {"role": null, "endpoint": "http://b", "failover_agents": ["main"]},
            "off": {"enabled": false, "health_gate": 1, "endpoint": "http://c"},
        }));
        let up = || Probe {
            reachable: true,
            models: (0..9).map(|n| n.to_string()).collect(),
            latency_ms: 12,
        };
        let row = |name: &str, probes: Vec<Probe>| {
            let chain = failover_chain(&agents, name);
            agent_row(name, &agents[name], "gpu", &chain, probes)
        };
        let main = row("main", vec![up()]);
        assert_eq!(
            main,
            json!({"name": "main", "role": "gateway", "lane": "gpu", "default": true, "enabled": true,
                "health_gate": false, "primary_up": true, "any_failover_up": false,
                "failover_only": false, "effective_up": true, "single_point_of_failure": true,
                "chain": [{"name": "main", "kind": "primary", "endpoint": "http://a", "model": "m",
                    "reachable": true, "latency_ms": 12,
                    "live_models": ["0", "1", "2", "3", "4", "5", "6", "7"]}]})
        );
        let peer = row("peer", vec![Probe::default(), up()]);
        assert_eq!(
            (
                &peer["role"],
                &peer["failover_only"],
                &peer["single_point_of_failure"]
            ),
            (&Value::Null, &json!(true), &json!(false))
        );
        let off = row("off", vec![up()]);
        assert_eq!((&off["enabled"], &off["role"]), (&json!(false), &json!("")));
        assert_eq!(
            council_counts(&[main.clone(), peer, off]),
            (
                json!({"mode": "council", "council_peers_up": 1, "council_distinct_up": 0}),
                json!({"agents_up": 3, "agents_total": 3, "spofs": ["main", "off"]}),
            )
        );
        assert_eq!(
            council_counts(&[main]).0["mode"],
            "single-agent (no council peers up)"
        );
    }

    #[test]
    fn settings_come_from_the_environment_then_the_file_then_the_defaults() {
        let bare = App::for_test(
            "[ports]\npgvector = 5433\n[dispatch]\nadmit_enable = \" true\"",
            &[],
        );
        let shown = bare.part::<Shown>();
        assert_eq!(
            [&shown.preempt, &shown.kv_fork, &shown.smartroute],
            [
                &json!({"enabled": false, "quantum_s": 8.0, "slice_tokens": 512}),
                &json!({"enabled": false, "paging_enabled": true, "slot": 0, "max_branches": 4}),
                &json!({"enabled": false, "budget": 0.0}),
            ]
        );
        assert_eq!(
            shown.priority_gate,
            json!({"enabled": true, "starvation_s": 4.0})
        );
        assert_eq!(shown.passport["enabled"], true);
        assert_eq!(shown.admission["enabled"], false);
        assert_eq!(shown.db_url, "http://localhost:5433");

        let set = App::for_test(
            "[dispatch]\nrr_enable = true\nrr_quantum_s = 2\nkv_paging_enable = false\n\
             agent_concurrency = 5\nlane_concurrency = 4\nlane_concurrency_cpu = 0\n\
             lane_concurrency_gpu_1 = 6\nadmit_enable = \"on\"\n\
             [knowledge]\nevict_enable = true\nevict_batch = 7\n\
             [cost]\nenable = \"maybe\"\nbudget_usd = 1.5",
            &[
                ("MIOS_RR_QUANTUM_S", "0"),
                ("MIOS_KNOWLEDGE_EVICT_BATCH", "junk"),
                ("MIOS_KNOWLEDGE_EVICT", "'no'"),
                ("MIOS_SKILLS_ENABLE", "NO"),
                ("MIOS_SKILLS_MIN_LENGTH", "5"),
                ("MIOS_PASSPORT_VERIFY_ON_READ", "yes"),
                ("MIOS_AGENT_LANE_CONCURRENCY_GPU_2", "9"),
            ],
        );
        let shown = set.part::<Shown>();
        assert_eq!(
            shown.preempt,
            json!({"enabled": true, "quantum_s": 0.0, "slice_tokens": 512})
        );
        assert_eq!(
            shown.knowledge_eviction,
            json!({"enabled": false, "dry_run": false, "interval_s": 3600, "ttl_days": 90,
                "max_rows": 50000, "batch": 7})
        );
        assert_eq!(shown.cost, json!({"enabled": true, "budget_usd": 1.5}));
        assert!(!shown.kv_paging);
        assert_eq!(shown.admission["enabled"], false);
        assert_eq!(
            (&shown.skills["enabled"], &shown.skills["min_length"]),
            (&json!(false), &json!(5))
        );
        assert!(shown.verify_on_read);
        let caps = ["cpu", "gpu-1", "gpu-2", "igpu"].map(|lane| lane_cap(&set, lane, 5));
        assert_eq!(caps, [1, 6, 9, 4]);
    }

    /// The names and order of a report's fields, two levels deep.
    fn fields(report: &Value) -> Vec<String> {
        let mut all = Vec::new();
        for (key, value) in report.as_object().unwrap() {
            all.push(key.clone());
            for inner in value.as_object().into_iter().flatten() {
                all.push(format!("{key}.{}", inner.0));
            }
        }
        all.sort();
        all
    }

    #[tokio::test]
    async fn the_routes_answer_with_every_block() {
        let app = App::for_test(
            "[ports]\nagent_pipe = 8700\npgvector = 5433\n[agents.a0]\nendpoint = \"http://127.0.0.1:1/v1\"\nmodel = \"m\"\n\
             [psi]\nenable = false",
            &[],
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        let service = router().with_state(app);
        tokio::spawn(async move { axum::serve(listener, service).await });
        let ask = |path: &str| {
            let url = format!("{at}{path}");
            async move { http::get(url).send().await.unwrap().json().await.unwrap() }
        };

        let cluster: Value = ask("/v1/cluster/health").await;
        assert_eq!(cluster["object"], "mios.cluster.health");
        assert_eq!(cluster["agents"][0]["effective_up"], false);
        assert!(cluster["psi"].is_object());
        assert_eq!(cluster["config_divergences"], 0);

        let scheduler: Value = ask("/v1/scheduler").await;
        for field in [
            "priority_gate.queued",
            "preempt.free_slots",
            "cost.by_lane",
            "kernel.modes",
        ] {
            assert!(fields(&scheduler).contains(&field.to_owned()), "{field}");
        }

        let health: Value = ask("/health").await;
        let passport = health["passport"].as_object().unwrap();
        assert_eq!(passport.keys().next_back().unwrap(), "verify_on_read");
        assert_eq!(
            (&health["status"], &health["port"]),
            (&json!("ok"), &json!(8700))
        );
        let version = health["version"].as_str();
        assert!(
            version.is_some_and(|v| !v.is_empty()),
            "version {version:?}"
        );
        assert_eq!(health["agents"]["a0"]["model"], "m");
        assert_eq!(health["psi"]["highest_resource"], Value::Null);
        assert_eq!(health["config_divergences"], 0);
    }

    #[tokio::test]
    async fn a_silent_database_holds_up_neither_the_answer_nor_more_than_one_thread() {
        let turn = Arc::new(tokio::sync::Mutex::new(()));
        let (release, silent) = std::sync::mpsc::channel::<()>();
        in_turn(turn.clone(), move || {
            let _ = silent.recv();
        })
        .await;
        let (ran, second) = std::sync::mpsc::channel();
        let again = ran.clone();
        in_turn(turn.clone(), move || again.send(()).unwrap()).await;
        assert!(second.try_recv().is_err());
        release.send(()).unwrap();
        in_turn(turn, move || ran.send(()).unwrap()).await;
        assert!(second.try_recv().is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs an empty PostgreSQL named by MIOS_PGVECTOR_HOST, _USER, _DB and MIOS_PORTS_PGVECTOR"]
    async fn settings_the_database_holds_differently_are_counted() {
        let login = mios_runtime::shared::mios_db_login::login().unwrap();
        let url = mios_runtime::shared::mios_db_login::url(&login);
        let (sql, link) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(link);
        // Two settings differ and one is the same; the verb is not counted here, but by the verb catalog.
        sql.batch_execute(
            "CREATE TABLE config_kv (scope text, key text, value jsonb, layer int);
             CREATE TABLE domain_verb (domain text, description text, verb_name text);
             CREATE TABLE verb (name text, sig text, desc_default text, section text, examples jsonb, tier text,
                permission text, cmd text, model_name text, hidden bool, aliases jsonb, conflict_group text,
                parallel_limit int, max_result_chars int, params jsonb);
             INSERT INTO config_kv VALUES ('dispatch', 'agent_concurrency', '-1', 0), ('ai', 'only_here', '1', 0),
                ('ai', 'db_authoritative', 'false', 0), ('verbs', 'only_here', '{\"sig\": \"x\"}', 0);",
        )
        .await
        .unwrap();
        let app = App::from_process();
        config_divergences(&app).await;
        drop(app.part::<Compared>().turn.lock().await); // a slow machine may pass the limit
        assert_eq!(config_divergences(&app).await, 2);
        assert_eq!(config_divergences(&app).await, 2);
    }
}
