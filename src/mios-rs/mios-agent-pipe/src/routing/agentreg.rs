// AI-hint: The registry of agents and research nodes, built from [agents.*] and [nodes.*], with each one's lane, role text and place in a fan-out.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/agentreg.py, src/mios-rs/mios-agent-pipe/src/routing/lanes_resolver.rs, src/mios-rs/mios-agent-pipe/src/kernel/config.rs
use crate::{
    app::{App, Part},
    kernel::config::{self, env_str, toml_section, Config},
    py,
    routing::hopbudget::effort_width,
    server::{
        enrich::is_remote_endpoint,
        registries::{agent_binding, opt_int_mb},
    },
    vram_scheduler::{endpoint_key, DispatchKnobs},
};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, PoisonError, RwLock},
};

/// Name to configuration, in registry order. Nodes are `node:<name>`, A2A peers `a2a:<id>`.
pub type Registry = Map<String, Value>;

/// The registry in use (`_AGENT_REGISTRY`): the one copy every module reads.
pub struct AgentRegistry {
    agents: RwLock<Arc<Registry>>,
    problem: Option<String>,
}

impl Part for AgentRegistry {
    fn build(app: &App) -> Self {
        let (mut agents, problem) = match load_agent_registry(app) {
            Ok(agents) => (agents, None),
            Err(why) => (Registry::new(), Some(why)),
        };
        if problem.is_none() {
            if let Err(why) = load_node_pool(app, &mut agents) {
                crate::warning!("node pool injection failed: {why}");
            }
        }
        AgentRegistry {
            agents: RwLock::new(Arc::new(agents)),
            problem,
        }
    }
}

impl AgentRegistry {
    /// Err when `[agents]` did not load and the catalog fail mode is "fail". Call it once before serving.
    pub fn check(&self) -> Result<(), String> {
        self.problem.clone().map_or(Ok(()), Err)
    }

    /// The registry as it is now; later changes do not show in it.
    pub fn all(&self) -> Arc<Registry> {
        self.agents
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn get(&self, name: &str) -> Option<Value> {
        self.all().get(name).cloned()
    }

    /// Add or replace one entry, such as an A2A peer.
    pub fn insert(&self, name: &str, cfg: Value) {
        let mut agents = self.agents.write().unwrap_or_else(PoisonError::into_inner);
        Arc::make_mut(&mut agents).insert(name.to_string(), cfg);
    }

    /// Put a newly loaded registry in place of the whole old one.
    pub fn replace(&self, agents: Registry) {
        *self.agents.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(agents);
    }
}

/// One `[agents.*]` or `[nodes.*]` table, read as the registry wants it.
struct Row<'a>(&'a Map<String, Value>);

impl Row<'_> {
    fn text(&self, key: &str, default: &str) -> String {
        self.0.get(key).map_or_else(|| default.to_owned(), py::str)
    }
    fn word(&self, key: &str, default: &str) -> String {
        self.text(key, default).trim().to_lowercase()
    }
    fn url(&self, key: &str) -> String {
        self.text(key, "").trim_end_matches('/').to_owned()
    }
    fn flag(&self, key: &str, default: bool) -> bool {
        self.0.get(key).map_or(default, py::truthy)
    }
    fn table(&self, key: &str) -> Value {
        self.0
            .get(key)
            .filter(|table| table.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}))
    }
    /// `list(row[key] or [])`
    fn list(&self, key: &str) -> Result<Vec<Value>, String> {
        match self.0.get(key).filter(|value| py::truthy(value)) {
            None => Ok(Vec::new()),
            Some(Value::Array(rows)) => Ok(rows.clone()),
            Some(Value::String(text)) => Ok(text.chars().map(|c| c.to_string().into()).collect()),
            Some(Value::Object(rows)) => Ok(rows.keys().cloned().map(Value::from).collect()),
            Some(_) => Err(format!("{key} is not a list")),
        }
    }
    fn names(&self, key: &str) -> Result<Vec<String>, String> {
        let names = self.list(key)?.iter().map(py::str).collect::<Vec<_>>();
        Ok(names.into_iter().filter(|n| !n.trim().is_empty()).collect())
    }
    /// The lane label of each place this agent answers, with its endpoint and model there. An explicit binding wins.
    fn engines(&self, lane: &str, endpoint: &str, model: &str) -> Value {
        let mut engines = Map::new();
        if !endpoint.is_empty() {
            let home = if lane.is_empty() { "gpu" } else { lane };
            engines.insert(home.into(), json!({"endpoint": endpoint, "model": model}));
        }
        let model_or = |own: String| {
            if own.is_empty() {
                model.to_owned()
            } else {
                own
            }
        };
        let cpu = self.url("cpu_endpoint");
        if !cpu.is_empty() {
            let cpu_model = model_or(self.text("cpu_model", ""));
            engines.insert("cpu".into(), json!({"endpoint": cpu, "model": cpu_model}));
        }
        let bindings = ["engines", "nodes"]
            .iter()
            .filter_map(|table| self.0.get(*table)?.as_object())
            .flatten();
        for (label, binding) in bindings {
            if py::truthy(&binding["endpoint"]) {
                let endpoint = py::str(&binding["endpoint"]);
                engines.insert(
                    label.to_lowercase().trim().to_owned(),
                    json!({
                        "endpoint": endpoint.trim_end_matches('/'),
                        "model": model_or(py::str_or_empty(&binding["model"])),
                    }),
                );
            }
        }
        Value::Object(engines)
    }
}

/// Err when a list holds something else than text or a token has a character that a label may not have.
fn validate(entry: &Value, lists: &[&str], tokens: &[&str]) -> Result<(), String> {
    let texts = |key: &&&str| {
        let rows = entry[**key].as_array();
        rows.is_some_and(|rows| rows.iter().all(Value::is_string))
    };
    if let Some(key) = lists.iter().find(|key| !texts(key)) {
        return Err(format!("{key} holds something else than text"));
    }
    let allowed = |c: char| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | ':' | '-')
    };
    for key in tokens {
        let token = entry[*key].as_str().unwrap_or_default();
        if !token.chars().all(allowed) {
            return Err(format!("malformed {key} {}", py::repr_str(token)));
        }
    }
    Ok(())
}

fn agent_entry(name: &str, row: &Row) -> Result<Value, String> {
    let endpoint = row.url("endpoint");
    let remote = is_remote_endpoint(&endpoint);
    let kind = row.word("kind", "");
    let enabled = row.flag("enabled", true);
    let may_be_away = matches!(
        kind.as_str(),
        "remote-http" | "cli" | "mobile" | "edge" | "node" | "a2a"
    );
    let model = row.text("model", name);
    let lane = row.word("lane", "");
    let timeout_s = match row.0.get("timeout_s").filter(|value| py::truthy(value)) {
        None => 0,
        Some(value) => py::int(value)
            .filter(|seconds| *seconds >= 0)
            .ok_or("timeout_s is not a whole number of seconds")?,
    };
    let transport = row.word("transport", if kind == "cli" { "cli" } else { "http" });
    let entry = json!({
        "endpoint": endpoint,
        "model": model,
        "role": row.text("role", "general"),
        "default": row.flag("default", false),
        "strengths": row.list("strengths")?,
        "lane": lane,
        "denied_verbs": row.list("denied_verbs")?,
        "allowed_verbs": row.list("allowed_verbs")?,
        "max_permission": row.word("max_permission", ""),
        "fanout": row.flag("fanout", true),
        "cpu_endpoint": row.url("cpu_endpoint"),
        "cpu_model": row.text("cpu_model", ""),
        "health_gate": row.flag("health_gate", may_be_away || !enabled || remote),
        "failover_agents": row.names("failover_agents")?,
        "research_only": row.flag("research_only", false),
        "kind": match kind.as_str() {
            "" if remote => "remote-http",
            "" => "local-http",
            kind => kind,
        },
        "enabled": enabled,
        "transport": transport,
        "timeout_s": timeout_s,
        "auth": row.table("auth"),
        "trust": row.table("trust"),
        "engines": row.engines(&lane, &endpoint, &model),
    });
    validate(
        &entry,
        &["strengths", "denied_verbs", "allowed_verbs"],
        &["lane", "kind", "transport"],
    )?;
    Ok(entry)
}

/// The header an agent's own endpoint gets, when its template is complete.
fn agent_auth(entry: &Value) -> Option<(String, String)> {
    let header = py::str_or_empty(&entry["auth"]["header_template"]);
    let header = header.trim();
    let place = config::hostport(entry["endpoint"].as_str()?);
    (!place.is_empty() && header.contains(':') && !header.contains("${"))
        .then(|| (place.to_owned(), header.to_owned()))
}

/// `[agents.*]` as registry rows, or the backend alone when there are none. It also rebuilds
/// `Config::agent_auth_by_hostport`. Err only when the catalog fail mode is "fail".
pub fn load_agent_registry(app: &App) -> Result<Registry, String> {
    let agents = toml_section(app, "agents");
    let tables = || {
        let rows = agents.as_object().into_iter().flatten();
        rows.filter_map(|(name, row)| Some((name, row.as_object()?)))
    };
    let defaults = agents["_defaults"].as_object();
    let mut registry = Registry::new();
    let mut auth = HashMap::new();
    let mut problem = None;
    for (name, own) in tables().filter(|(name, _)| !name.starts_with('_')) {
        let mut row = defaults.cloned().unwrap_or_default();
        row.extend(own.clone());
        match agent_entry(name, &Row(&row)) {
            Ok(entry) => {
                auth.extend(agent_auth(&entry));
                registry.insert(name.clone(), entry);
            }
            // The agents before it stay; the rest are not read.
            Err(why) => {
                problem = Some(format!("agent {}: {why}", py::repr_str(name)));
                break;
            }
        }
    }
    let config = app.part::<Config>();
    *config
        .agent_auth_by_hostport
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = auth;
    if let Some(why) = problem {
        crate::warning!("agent registry load failed: {why}; using fallback");
        let mode = env_str(app, "MIOS_CATALOG_FAIL_MODE", "warn");
        if mode.trim().to_lowercase() == "fail" {
            return Err(why);
        }
    }
    if registry.is_empty() {
        registry.insert(
            "hermes".into(),
            json!({
                "endpoint": config.backend, "model": config.backend_model,
                "role": "general", "default": true, "strengths": [],
            }),
        );
    }
    Ok(registry)
}

fn node_entry(row: &Row, endpoint: &str, research_only: bool) -> Result<Value, String> {
    let or = |text: String, default: &str| {
        if text.is_empty() {
            default.to_owned()
        } else {
            text
        }
    };
    let lane = or(row.word("lane", ""), "gpu");
    let model = or(
        py::str_or_empty(row.0.get("model").unwrap_or(&Value::Null)),
        "mios-agent",
    );
    let local = endpoint.contains("localhost") || endpoint.contains("127.0.0.1");
    let mut strengths = row.list("strengths")?;
    if strengths.is_empty() {
        strengths = ["research", "web_search", "summarize"]
            .map(Value::from)
            .into();
    }
    let size = |key: &str| opt_int_mb(row.0.get(key).unwrap_or(&Value::Null));
    let mut entry = json!({
        "endpoint": endpoint,
        "model": model,
        "role": row.text("role", "research"),
        "job": row.text(
            "job",
            "Concurrent research worker -- one MiOS-Agent brain dispatched on this node to research a facet in \
             parallel with the rest of the pool.",
        ),
        "default": false,
        "strengths": strengths,
        "lane": lane,
        "blade": row.text("blade", "").trim(),
        "sub_lane": row.word("sub_lane", ""),
        "vram_mb": size("vram_mb"),
        "ram_mb": size("ram_mb"),
        "tool_capable": row.flag("tool_capable", true),
        "fanout": row.flag("fanout", true),
        "cpu_endpoint": row.url("cpu_endpoint"),
        "cpu_model": row.text("cpu_model", ""),
        "api": row.word("api", ""),
        "health_gate": row.flag("health_gate", !local),
        "failover_agents": row.names("failover_agents")?,
        "research_only": row.flag("research_only", research_only),
    });
    // `kind` may name a hardware role; `model_kind` says what the model can do. Only text counts.
    for key in ["kind", "model_kind"] {
        let word = row.0.get(key).and_then(Value::as_str).unwrap_or_default();
        if !word.trim().is_empty() {
            entry[key] = word.trim().to_lowercase().into();
        }
    }
    if let Some(thinking) = row.table("chat_template_kwargs")["enable_thinking"].as_bool() {
        entry["chat_template_kwargs"] = json!({"enable_thinking": thinking});
    }
    entry["engines"] = row.engines(&lane, endpoint, &model);
    Ok(entry)
}

/// Add `[nodes.*]` to `registry`. A node that does not validate is logged and left out; on Err the nodes before the
/// unreadable one stay.
pub fn load_node_pool(app: &App, registry: &mut Registry) -> Result<(), String> {
    let nodes = toml_section(app, "nodes");
    let research_only = app.part::<DispatchKnobs>().nodes_research_only;
    let mut added = 0;
    for (name, table) in nodes.as_object().into_iter().flatten() {
        let Some(row) = table.as_object().map(Row) else {
            continue;
        };
        let endpoint = row.url("endpoint");
        if endpoint.is_empty() {
            continue;
        }
        let entry = node_entry(&row, &endpoint, research_only)
            .map_err(|why| format!("node {}: {why}", py::repr_str(name)))?;
        let tokens = ["lane", "sub_lane", "api", "kind", "model_kind"];
        if let Err(why) = validate(&entry, &["strengths"], &tokens) {
            crate::warning!("node {} rejected: {why}", py::repr_str(name));
            continue;
        }
        registry.insert(format!("node:{name}"), entry);
        added += 1;
    }
    if added > 0 {
        crate::info!("node pool: injected {added} research-worker node(s)");
    }
    Ok(())
}

/// cpu, gpu, igpu, accelerator or mobile: the row's own lane, else a guess from its endpoint and model.
pub fn agent_lane(app: &App, cfg: &Value) -> String {
    let text = |key: &str| cfg.get(key).map(py::str).unwrap_or_default();
    let lane = text("lane").trim().to_lowercase();
    if matches!(
        lane.as_str(),
        "cpu" | "gpu" | "igpu" | "accelerator" | "mobile"
    ) {
        return lane;
    }
    let (endpoint, model) = (text("endpoint"), text("model").to_lowercase());
    let on =
        |key: &str, default: &str| endpoint.contains(&format!(":{}", env_str(app, key, default)));
    if on("MIOS_PORTS_LLM_LIGHT", "8500") || model.contains("igpu") {
        "igpu"
    } else if on("MIOS_PORTS_DAEMON_AGENT", "8740")
        || on("MIOS_PORTS_CPU_NODE", "8510")
        || model.contains("cpu")
    {
        "cpu"
    } else {
        "gpu"
    }
    .into()
}

/// The planner's list of the agents in `registry`, which may be only the live ones; "" for none.
pub fn render_agent_catalog(app: &App, registry: &Registry) -> String {
    if registry.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "  -- sub-agents (delegate a sub-task via an `agent` node) --\n  \
         every agent wields ALL MiOS tools/recipes/skills; pick by the JOB it\n  \
         is best at + its compute lane (spread work across lanes), NOT by tools:",
    );
    let mut agents: Vec<_> = registry.iter().collect();
    agents.sort_by_key(|(name, _)| *name);
    for (name, cfg) in agents {
        let mut job = py::str_or_empty(&cfg["job"]).trim().to_owned();
        if job.is_empty() {
            job = cfg.get("role").map_or_else(|| "general".into(), py::str);
            let strengths = cfg["strengths"].as_array().into_iter().flatten();
            let strengths = strengths.map(py::str).collect::<Vec<_>>().join(", ");
            if !strengths.is_empty() {
                job += &format!(" ({strengths})");
            }
        }
        let lane = agent_lane(app, cfg);
        out += &format!("\n{:<24}[{lane} lane] -- {job}", format!("  {name}"));
    }
    out
}

const ROLE_SYSTEM_DIR: &str = "/etc/mios/ai/v1/role-systems";

/// The role instructions kept for this agent on the machine; "" when there are none.
pub fn role_system(_app: &App, aname: &str) -> String {
    role_text(Path::new(ROLE_SYSTEM_DIR), aname)
}

fn role_text(dir: &Path, aname: &str) -> String {
    if aname.is_empty() {
        return String::new();
    }
    std::fs::read_to_string(dir.join(format!("{aname}.md")))
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

/// `pool` in its own order with one agent for each endpoint and model, cut to the width the effort level allows.
pub fn dedup_pool_by_target(app: &Arc<App>, pool: &[String]) -> Vec<String> {
    let agents = app.part::<AgentRegistry>().all();
    let mut out = one_per_target(&agents, pool, |cfg| agent_binding(app, cfg, None));
    let widest = config::dispatch_num(app, "MIOS_SWARM_MAX_WIDTH", "swarm_max_width", 6);
    if widest > 0 {
        let effort = config::env_set(app, "MIOS_EFFORT").unwrap_or_else(|| "max".into());
        out.truncate(effort_width(&effort.trim().to_lowercase(), 2, widest));
    }
    out
}

/// Of the agents that share a target, a node comes first, then a general agent, then a research one. A server that
/// batches its calls takes any number of agents.
fn one_per_target(
    agents: &Registry,
    pool: &[String],
    bind: impl Fn(&Value) -> (String, String),
) -> Vec<String> {
    let none = json!({});
    let cfg = |name: &str| agents.get(name).unwrap_or(&none);
    let rank = |name: &str| match name {
        name if name.starts_with("node:") => 0,
        name if py::truthy(&cfg(name)["research_only"]) => 2,
        _ => 1,
    };
    let mut ranked: Vec<&String> = pool.iter().collect();
    ranked.sort_by_key(|name| (rank(name), *name));
    let mut seen = HashSet::new();
    let mut keep = HashSet::new();
    for name in ranked {
        let (endpoint, model) = bind(cfg(name));
        let api = py::str_or_empty(&cfg(name)["api"]).trim().to_lowercase();
        let batches = matches!(api.as_str(), "openai" | "sglang" | "vllm");
        let target = if endpoint.is_empty() || batches {
            (format!("@{name}"), String::new())
        } else {
            (endpoint_key(&endpoint), model)
        };
        if seen.insert(target) {
            keep.insert(name);
        }
    }
    pool.iter()
        .filter(|name| keep.contains(name))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::fanout::council_lanes;

    #[tokio::test]
    async fn agents_and_nodes_are_read_from_their_tables() {
        let toml = r#"
[agents._defaults]
role = "general"
strengths = ["x"]
[agents.near]
endpoint = "http://localhost:8643/v1/"
model = "lm"
lane = " CPU "
cpu_endpoint = "http://c:3/v1"
engines.GPU = { endpoint = "http://g:2/v1/", model = "gm" }
[agents.far]
endpoint = "http://10.1.2.3:9000/v1"
auth.header_template = "Authorization: Bearer ${TOKEN}"
[agents.unset]
endpoint = "http://10.1.2.4:9000/v1"
auth.header_template = "Authorization: Bearer ${NO_TOKEN}"
[agents.home]
endpoint = "http://h:1/v1"
model = "m"
lane = ""
cpu_endpoint = "http://c:3/v1"
cpu_model = "cm"
[agents.moved]
endpoint = "http://h:1/v1"
model = "m"
engines.GPU = { endpoint = "http://g:2/v1/", model = "gm" }
"#;
        let app = App::for_test(toml, &[("TOKEN", "tok123")]);
        let agents = load_agent_registry(&app).unwrap();
        assert_eq!(
            py::dumps(&agents["near"]),
            r#"{"endpoint": "http://localhost:8643/v1", "model": "lm", "role": "general", "default": false, "strengths": ["x"], "lane": "cpu", "denied_verbs": [], "allowed_verbs": [], "max_permission": "", "fanout": true, "cpu_endpoint": "http://c:3/v1", "cpu_model": "", "health_gate": false, "failover_agents": [], "research_only": false, "kind": "local-http", "enabled": true, "transport": "http", "timeout_s": 0, "auth": {}, "trust": {}, "engines": {"cpu": {"endpoint": "http://c:3/v1", "model": "lm"}, "gpu": {"endpoint": "http://g:2/v1", "model": "gm"}}}"#
        );
        for (name, key, expected) in [
            ("far", "model", json!("far")),
            ("far", "health_gate", json!(true)),
            ("far", "kind", json!("remote-http")),
            // No lane means the graphics card; a binding of its own there wins over the endpoint.
            (
                "home",
                "engines",
                json!({"gpu": {"endpoint": "http://h:1/v1", "model": "m"}, "cpu": {"endpoint": "http://c:3/v1", "model": "cm"}}),
            ),
            (
                "moved",
                "engines",
                json!({"gpu": {"endpoint": "http://g:2/v1", "model": "gm"}}),
            ),
        ] {
            assert_eq!(agents[name][key], expected, "{name}.{key}");
        }
        let config = app.part::<Config>();
        let auth = config.agent_auth_by_hostport.lock().unwrap().clone();
        let known = (
            "10.1.2.3:9000".into(),
            "Authorization: Bearer tok123".into(),
        );
        assert_eq!(auth, HashMap::from([known]));

        let toml = format!("{toml}[agents.bad]\nlane = \"a b\"\n[agents.later]\n");
        let kept = load_agent_registry(&App::for_test(&toml, &[])).unwrap();
        assert_eq!(
            kept.keys().collect::<Vec<_>>(),
            ["near", "far", "unset", "home", "moved"]
        );
        let strict = App::for_test(&toml, &[("MIOS_CATALOG_FAIL_MODE", "fail")]);
        assert_eq!(
            strict.part::<AgentRegistry>().check(),
            Err("agent 'bad': malformed lane 'a b'".into())
        );

        // Without agents the backend answers.
        let app = App::for_test("", &[("MIOS_AGENT_PIPE_BACKEND", "http://b:1/v1")]);
        assert_eq!(
            py::dumps(&Value::Object(load_agent_registry(&app).unwrap())),
            r#"{"hermes": {"endpoint": "http://b:1/v1", "model": "hermes-agent", "role": "general", "default": true, "strengths": []}}"#
        );

        // Nodes: only well-formed settings are kept.
        let toml = r#"
[nodes.a]
endpoint = "http://10.0.0.9:1/v1"
model = "ma"
lane = "cpu"
kind = "Blade"
vram_mb = "12.5"
blade = "potato"
chat_template_kwargs = { enable_thinking = true, other = "x" }
[nodes.inert]
endpoint = ""
[nodes.odd]
endpoint = "http://localhost:2/v1"
kind = ["embedding"]
model_kind = { kind = "asr" }
chat_template_kwargs = { enable_thinking = "true" }
[nodes.refused]
endpoint = "http://h:3/v1"
strengths = [1]
"#;
        let mut nodes = Registry::new();
        load_node_pool(&App::for_test(toml, &[]), &mut nodes).unwrap();
        assert_eq!(nodes.keys().collect::<Vec<_>>(), ["node:a", "node:odd"]);
        assert_eq!(
            py::dumps(&nodes["node:a"]),
            r#"{"endpoint": "http://10.0.0.9:1/v1", "model": "ma", "role": "research", "job": "Concurrent research worker -- one MiOS-Agent brain dispatched on this node to research a facet in parallel with the rest of the pool.", "default": false, "strengths": ["research", "web_search", "summarize"], "lane": "cpu", "blade": "potato", "sub_lane": "", "vram_mb": 12, "ram_mb": 0, "tool_capable": true, "fanout": true, "cpu_endpoint": "", "cpu_model": "", "api": "", "health_gate": true, "failover_agents": [], "research_only": false, "kind": "blade", "chat_template_kwargs": {"enable_thinking": true}, "engines": {"cpu": {"endpoint": "http://10.0.0.9:1/v1", "model": "ma"}}}"#
        );
        assert_eq!(
            py::dumps(&nodes["node:odd"]),
            r#"{"endpoint": "http://localhost:2/v1", "model": "mios-agent", "role": "research", "job": "Concurrent research worker -- one MiOS-Agent brain dispatched on this node to research a facet in parallel with the rest of the pool.", "default": false, "strengths": ["research", "web_search", "summarize"], "lane": "gpu", "blade": "", "sub_lane": "", "vram_mb": 0, "ram_mb": 0, "tool_capable": true, "fanout": true, "cpu_endpoint": "", "cpu_model": "", "api": "", "health_gate": false, "failover_agents": [], "research_only": false, "engines": {"gpu": {"endpoint": "http://localhost:2/v1", "model": "mios-agent"}}}"#
        );

        let toml = format!("{toml}[nodes.b]\nendpoint = \"http://h:4\"\nstrengths = 5\n");
        let app = App::for_test(&toml, &[("MIOS_NODES_RESEARCH_ONLY", "yes")]);
        let mut nodes = Registry::new();
        let failed = load_node_pool(&app, &mut nodes);
        assert_eq!(failed, Err("node 'b': strengths is not a list".into()));
        assert_eq!(nodes["node:a"]["research_only"], true);

        // The council reads what the loader kept: `kind` may be a hardware role, and two models may share a server.
        let toml = r#"
[ports]
agent_pipe = 1
llm_light = 2
pgvector = 3
[dispatch]
council_max = 8
council_beside_answer = true
[nodes]
a = { endpoint = "http://localhost:1/v1", model = "model-a", lane = "cpu", kind = "Blade", model_kind = "chat", chat_template_kwargs = { enable_thinking = true, unreviewed = "ignored" } }
b = { endpoint = "http://localhost:1/v1", model = "model-b", lane = "cpu", kind = "Node" }
embed = { endpoint = "http://localhost:2/v1", model = "embed", model_kind = "embedding" }
asr = { endpoint = "http://localhost:3/v1", model = "asr", kind = "asr" }
"#;
        let writer = ("http://localhost:9/v1".to_owned(), "w".to_owned());
        let council = council_lanes(&App::for_test(toml, &[]), Some(&writer)).await;
        let members: Vec<_> = council.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(members, ["node:a", "node:b"]);
        let thinking = &council[0].1["chat_template_kwargs"];
        assert_eq!(thinking, &json!({"enable_thinking": true}));
    }

    #[test]
    fn an_agent_has_a_lane_a_role_and_a_place_in_the_pool() {
        let app = App::for_test("", &[("MIOS_PORTS_CPU_NODE", "7")]);
        let plain = App::for_test("", &[]);
        for (app, cfg, lane) in [
            (&app, json!({"lane": "IGPU"}), "igpu"),
            (&app, json!({"endpoint": "http://h:8500/v1"}), "igpu"),
            (&app, json!({"model": "mios-iGPU"}), "igpu"),
            (
                &app,
                json!({"lane": "edge", "endpoint": "http://h:7/v1"}),
                "cpu",
            ),
            (&plain, json!({"endpoint": "http://h:8510/v1"}), "cpu"),
            (&plain, json!({"endpoint": "http://h:8740/v1"}), "cpu"),
            (&app, json!({"model": "mios-agent-cpu"}), "cpu"),
            (&app, json!({"endpoint": "http://h:9999/v1"}), "gpu"),
        ] {
            assert_eq!(agent_lane(app, &cfg), lane, "{cfg}");
        }
        let agents = json!({
            "rsrch": {"role": "research", "strengths": ["web", "x"], "endpoint": "http://h:7/v1"},
            "a-name-longer-than-the-column": {"job": " writes code ", "lane": "gpu"},
        });
        assert_eq!(
            render_agent_catalog(&app, agents.as_object().unwrap()),
            "  -- sub-agents (delegate a sub-task via an `agent` node) --\n  every agent wields ALL MiOS tools/recipes/skills; pick by the JOB it\n  is best at + its compute lane (spread work across lanes), NOT by tools:\n  a-name-longer-than-the-column[gpu lane] -- writes code\n  rsrch                 [cpu lane] -- research (web, x)"
        );
        assert_eq!(render_agent_catalog(&app, &Registry::new()), "");

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("coder.md"), "  ROLE OVERLAY  \n").unwrap();
        std::fs::write(dir.path().join("odd.md"), [0xff]).unwrap();
        for (name, text) in [
            ("coder", "ROLE OVERLAY"),
            ("odd", ""),
            ("nope", ""),
            ("", ""),
        ] {
            assert_eq!(role_text(dir.path(), name), text, "role {name:?}");
        }

        let names = |rows: &[&str]| rows.iter().map(|row| row.to_string()).collect::<Vec<_>>();
        let agents = json!({
            "a": {"endpoint": "http://h:1/v1", "model": "m"},
            "b": {"endpoint": "http://h:1/v1", "model": "m"},
            "node:n": {"endpoint": "http://h:1/v1", "model": "m"},
            "c": {"endpoint": "http://h:2/v1", "model": "m", "research_only": true},
            "d": {"endpoint": "http://h:2/other", "model": "m"},
            "s1": {"endpoint": "http://h:3/v1", "model": "m", "api": "openai"},
            "s2": {"endpoint": "http://h:3/v1", "model": "m", "api": "OpenAI"},
            "peer": {},
        });
        let bind = |cfg: &Value| {
            let [endpoint, model] = ["endpoint", "model"].map(|key| py::str_or_empty(&cfg[key]));
            (endpoint, model)
        };
        let pool = names(&["a", "b", "node:n", "c", "d", "s1", "s2", "peer", "unknown"]);
        assert_eq!(
            one_per_target(agents.as_object().unwrap(), &pool, bind),
            ["node:n", "d", "s1", "s2", "peer", "unknown"]
        );

        let agents = "[agents.a]\nendpoint = \"http://h:1\"\n[agents.b]\nendpoint = \"http://h:2\"\n[agents.c]\nendpoint = \"http://h:3\"\n";
        let (width, effort) = ("MIOS_SWARM_MAX_WIDTH", "MIOS_EFFORT");
        for (env, kept) in [
            (&[][..], "cba"),
            (&[(width, "2")], "cb"),
            (&[(effort, "low")], "c"),
            (&[(effort, "low"), (width, "0")], "cba"),
        ] {
            let pool = dedup_pool_by_target(&App::for_test(agents, env), &names(&["c", "b", "a"]));
            assert_eq!(pool.join(""), kept, "{env:?}");
        }
    }
}
