// AI-hint: What the server works out once at start from the configuration and the catalogs: routing phrases, fast-path verbs, council settings and the agent contract, plus the reload of agents and peers without a restart.
// AI-related: usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/routing/agentreg.rs, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs, src/mios-rs/mios-agent-pipe/src/scheduler/vram.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_client.rs
use crate::{
    app::{App, Part},
    ctx,
    federation::a2a_client::{a2a_client_startup, A2aPeers},
    kernel::config::{env_str, Config},
    py,
    routing::{
        agentreg::{
            agent_lane, load_agent_registry, load_node_pool, render_agent_catalog, AgentRegistry,
        },
        endpoints::EndpointHints,
        routing::load_routing_phrases,
        toolsurface::invalidate_worker_cache,
        verbcatalog::VerbCatalog,
    },
    scheduler::vram::rebuild_blade_topology,
    server::settings::Settings,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashSet},
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

/// `_conv_key_var`: the chat this request belongs to. Read it with `conv_key`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvKey(pub String);

/// `_conv_key_var.get()`: "default" when unset.
pub fn conv_key() -> String {
    ctx::get::<ConvKey>().map_or_else(|| "default".to_owned(), |key| key.0)
}

/// `_LAUNCH_VERBS`: the verbs that open something.
pub const LAUNCH_VERBS: [&str; 4] = ["open_app", "launch_app", "launch_verified", "open_url"];

/// `_DISPATCH_CFG`: whether and how widely a turn also goes to other agents.
pub struct DispatchCfg {
    pub enable: bool,
    /// At least 1 and at least the configured `fanout_min`, unless the environment sets it lower.
    pub fanout_max: i64,
    /// Lower case; "relevance" when empty.
    pub mode: String,
}

impl Part for DispatchCfg {
    fn build(app: &App) -> Self {
        let config = app.part::<Config>();
        let table = &config.dispatch;
        let count = |key: &str, default: i64| match table.get(key) {
            Some(value) => py::int(value).ok_or(format!("{key} is not a number")),
            None => Ok(default),
        };
        let mut cfg = DispatchCfg {
            enable: table.get("enable").is_none_or(py::truthy),
            fanout_max: 2,
            mode: "relevance".to_owned(),
        };
        let widest =
            count("fanout_min", 1).and_then(|least| Ok(count("fanout_max", 2)?.max(least).max(1)));
        match widest {
            Ok(widest) => {
                cfg.fanout_max = widest;
                cfg.mode = mode(&table.get("mode").map_or(String::new(), py::str));
            }
            // The settings after an unreadable one keep their defaults.
            Err(why) => crate::warning!("dispatch cfg load failed: {why}; using defaults"),
        }
        let set = Value::String(env_str(app, "MIOS_DISPATCH_FANOUT_MAX", ""));
        if let Some(widest) = py::int(&set) {
            cfg.fanout_max = widest.max(1);
        }
        cfg.mode = mode(&env_str(app, "MIOS_DISPATCH_MODE", &cfg.mode));
        cfg
    }
}

fn mode(text: &str) -> String {
    let mode = text.trim().to_lowercase();
    if mode.is_empty() {
        return "relevance".to_owned();
    }
    mode
}

/// The phrase lists of `[routing]`: lower case, longest first. A field ending in `_alt` is the
/// escaped phrases joined with `|` for use inside a pattern, "" when there are none.
pub struct RoutingPhrases {
    pub launch_fillers: Vec<String>,
    pub launch_lead_words: HashSet<String>,
    pub launch_trail_words: HashSet<String>,
    /// This list and the next two are not yet normalized as `routing::routing` compares them.
    pub launch_followup_phrases: Vec<String>,
    pub launch_retry_phrases: Vec<String>,
    pub launch_followup_exclude_phrases: Vec<String>,
    pub remember_triggers: Vec<String>,
    pub web_search_triggers: Vec<String>,
    pub web_search_contexts: Vec<String>,
    pub location_sensitive_phrases: Vec<String>,
    pub browser_action_alt: String,
    pub compound_action_alt: String,
    pub compound_connective_alt: String,
}

impl Part for RoutingPhrases {
    fn build(app: &App) -> Self {
        let phrases = |key: &str| load_routing_phrases(app, key);
        let words = |key: &str| phrases(key).into_iter().collect();
        let either = |key: &str| {
            let escaped: Vec<_> = phrases(key).iter().map(|p| regex::escape(p)).collect();
            escaped.join("|")
        };
        RoutingPhrases {
            launch_fillers: phrases("launch_filler_phrases"),
            launch_lead_words: words("launch_target_lead_phrases"),
            launch_trail_words: words("launch_target_trail_phrases"),
            launch_followup_phrases: phrases("launch_followup_phrases"),
            launch_retry_phrases: phrases("launch_retry_phrases"),
            launch_followup_exclude_phrases: phrases("launch_followup_exclude_phrases"),
            remember_triggers: phrases("remember_trigger_phrases"),
            web_search_triggers: phrases("web_search_trigger_phrases"),
            web_search_contexts: phrases("web_search_trigger_contexts"),
            location_sensitive_phrases: phrases("location_sensitive_phrases"),
            browser_action_alt: either("browser_action_verbs"),
            compound_action_alt: either("compound_actions"),
            compound_connective_alt: either("compound_connectives"),
        }
    }
}

/// The sets of verbs the fast paths treat specially, taken from the verb catalog's sections.
pub struct VerbSets {
    /// `_FASTPATH_VERBS`: window and app control, scheduling, memory and PC input.
    pub fastpath: BTreeSet<String>,
    /// `_OS_CONTROL_ACTION_VERBS`: the window and app control verbs with write permission.
    pub os_control_action: BTreeSet<String>,
    /// `_LAUNCH_TRIGGERS`: the first word of each launch verb that is a fast-path verb.
    pub launch_triggers: BTreeSet<String>,
}

impl Part for VerbSets {
    fn build(app: &App) -> Self {
        let settings = app.part::<Settings>();
        VerbSets::of(
            &app.part::<VerbCatalog>().verbs,
            settings.memory_verbs,
            &settings.os_control_section,
            [&settings.schedule_section, &settings.pc_input_section],
        )
    }
}

impl VerbSets {
    /// The memory verbs count whether or not the catalog has them.
    fn of(verbs: &Value, memory: &[&str], os_control: &str, others: [&str; 2]) -> Self {
        let mut fastpath: BTreeSet<String> = memory.iter().map(|verb| verb.to_string()).collect();
        let mut os_control_action = BTreeSet::new();
        for (name, cfg) in verbs.as_object().into_iter().flatten() {
            let section = text(cfg, "section");
            if section == os_control || others.contains(&section.as_str()) {
                fastpath.insert(name.clone());
            }
            if section == os_control && text(cfg, "permission").to_lowercase() == "write" {
                os_control_action.insert(name.clone());
            }
        }
        let launch_triggers = LAUNCH_VERBS
            .iter()
            .filter(|verb| fastpath.contains(**verb))
            .filter_map(|verb| verb.split('_').next())
            .map(str::to_owned)
            .collect();
        VerbSets {
            fastpath,
            os_control_action,
            launch_triggers,
        }
    }
}

/// `str(table.get(key, ""))`
fn text(table: &Value, key: &str) -> String {
    table.get(key).map_or(String::new(), py::str)
}

/// The planner's text for the agents the server started with; a reload does not change it.
pub struct AgentCatalog {
    /// `_AGENT_CATALOG_RENDERED`
    pub rendered: String,
}

impl Part for AgentCatalog {
    fn build(app: &App) -> Self {
        let mut agents = (*app.part::<AgentRegistry>().all()).clone();
        // Peers found since the start are not part of it.
        agents.retain(|name, _| !name.starts_with("a2a:"));
        AgentCatalog {
            rendered: render_agent_catalog(app, &agents),
        }
    }
}

/// The contract file's text as it was at start.
struct AgentContract(String);

impl Part for AgentContract {
    fn build(app: &App) -> Self {
        let settings = app.part::<Settings>();
        let texts = settings.agent_contract_paths.iter();
        let found = texts
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .find(|text| !text.trim().is_empty());
        AgentContract(found.map_or(String::new(), |text| {
            without_quotes(text.replace("\r\n", "\n").replace('\r', "\n").trim())
        }))
    }
}

/// The text without its block quotes, or all of it when it is nothing else.
fn without_quotes(text: &str) -> String {
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('>'))
        .collect();
    let body = kept.join("\n");
    match body.trim() {
        "" => text.to_owned(),
        body => body.to_owned(),
    }
}

/// The rules given to every agent; "" when no contract file is readable.
pub fn agent_contract(app: &Arc<App>) -> String {
    app.part::<AgentContract>().0.clone()
}

/// Endpoint and model for an agent, on `engine` when the agent has it there, else its default.
/// A slow light lane always gets the small model.
pub fn agent_binding(app: &Arc<App>, cfg: &Value, engine: Option<&str>) -> (String, String) {
    let on_engine = engine
        .filter(|name| !name.is_empty())
        .and_then(|name| cfg.get("engines")?.get(name.to_lowercase().trim()))
        .filter(|binding| binding.get("endpoint").is_some_and(py::truthy));
    let (ep, model) = match on_engine {
        Some(binding) => {
            let model = binding.get("model").filter(|model| py::truthy(model));
            let model = model.map_or_else(|| text(cfg, "model"), py::str);
            (text(binding, "endpoint"), model)
        }
        None => (text(cfg, "endpoint"), text(cfg, "model")),
    };
    let mut ep = ep.trim_end_matches('/').to_owned();
    if ep.is_empty() && on_engine.is_none() {
        let backend = &app.part::<Config>().backend;
        ep = backend.trim_end_matches('/').to_owned();
    }
    let model = cap_cpu_lane_model(app, &ep, model);
    (ep, model)
}

/// The small model on this machine's own slow lanes, else `model`.
fn cap_cpu_lane_model(app: &Arc<App>, ep: &str, model: String) -> String {
    let local = ep.contains("localhost") || ep.contains("127.0.0.1");
    let settings = app.part::<Settings>();
    if local && !settings.cpu_lane_micro_model.is_empty() && is_slow_lane_ep(app, ep) {
        return settings.cpu_lane_micro_model.clone();
    }
    model
}

/// Whether an endpoint is one of the CPU or integrated-graphics lanes.
pub fn is_slow_lane_ep(app: &Arc<App>, ep: &str) -> bool {
    let hints = app.part::<EndpointHints>();
    let mut lanes = hints.cpu_lane.iter().filter(|hint| !hint.is_empty());
    lanes.any(|hint| ep.contains(hint.as_str()))
}

/// An agent's role, lane and strengths, sorted: what its card advertises and what routing matches.
pub fn agent_skill_tags(app: &Arc<App>, cfg: &Value) -> Vec<String> {
    let role = cfg.get("role").map_or("general".to_owned(), py::str);
    let strengths = cfg.get("strengths").and_then(Value::as_array);
    let tags: BTreeSet<String> = std::iter::once(role)
        .chain(strengths.into_iter().flatten().map(py::str))
        .map(|tag| tag.trim().to_lowercase())
        .chain([agent_lane(app, cfg)])
        .filter(|tag| !tag.is_empty())
        .collect();
    tags.into_iter().collect()
}

/// A `vram_mb` or `ram_mb` setting as whole MB; 0 (unknown) when unset or not a number.
pub fn opt_int_mb(value: &Value) -> i64 {
    py::float(value)
        .filter(|mb| mb.is_finite())
        .map_or(0, |mb| mb as i64)
}

/// `text` without the mode and model lines an agent's own interface leaked into it.
pub fn strip_agent_chrome(text: &str) -> String {
    static CHROME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*>?[ \t]*\w{2,10}[ \t]*·[ \t]*[\w./:+-]{2,}[ \t]*$")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    let stripped = CHROME.replace_all(text, "");
    if stripped.trim() == text.trim() {
        return text.to_owned();
    }
    stripped.trim().to_owned()
}

/// Held while the registry and the topology built from it are replaced, so two reloads cannot mix them.
#[derive(Default)]
struct Reloading(Mutex<()>);

impl Part for Reloading {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

/// The number of agents and nodes now registered. Blocking. On Err the old registry stays.
fn reload_agents(app: &Arc<App>) -> Result<usize, String> {
    let reloading = app.part::<Reloading>();
    let _held = reloading.0.lock().unwrap_or_else(PoisonError::into_inner);
    // Rendered from the first registry, even when nothing has asked for it yet.
    app.part::<AgentCatalog>();
    let mut agents = load_agent_registry(app)?;
    load_node_pool(app, &mut agents)?;
    let count = agents.len();
    app.part::<AgentRegistry>().replace(agents);
    rebuild_blade_topology(app);
    Ok(count)
}

/// Build the agents and nodes again from the configuration in use, and read and probe the A2A peers again, without a
/// restart. An edited mios.toml shows only after `kernel::config::reload`. Returns `{reason}` with `agents` or
/// `agents_error`, and `a2a_peers` or `a2a_error`.
pub fn reload_membership<'a>(app: &'a Arc<App>, reason: &'a str) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        let mut out = json!({ "reason": reason });
        let own = app.clone();
        let agents = tokio::task::spawn_blocking(move || reload_agents(&own)).await;
        match agents.unwrap_or_else(|e| Err(e.to_string())) {
            Ok(count) => out["agents"] = json!(count),
            Err(why) => {
                out["agents_error"] = json!(py::head(&why, 160));
                crate::warning!("membership reload: agent registry refresh failed: {why}");
            }
        }
        // Stale peers go; the probes bring back the live ones.
        app.part::<A2aPeers>().lock().peers.clear();
        match a2a_client_startup(app).await {
            Ok(()) => out["a2a_peers"] = json!(app.part::<A2aPeers>().lock().peers.len()),
            Err(why) => {
                out["a2a_error"] = json!(py::head(&why, 160));
                crate::warning!("membership reload: a2a peer refresh failed: {why}");
            }
        }
        invalidate_worker_cache(app);
        crate::info!("membership reloaded ({reason}): {}", py::repr(&out));
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dispatch(toml: &str, env: &[(&str, &str)]) -> (bool, i64, String) {
        let cfg = App::for_test(&format!("[dispatch]\n{toml}"), env).part::<DispatchCfg>();
        (cfg.enable, cfg.fanout_max, cfg.mode.clone())
    }

    #[test]
    fn the_dispatch_configuration_falls_back_field_by_field() {
        let is = |enable, widest, mode: &str| (enable, widest, mode.to_owned());
        assert_eq!(dispatch("", &[]), is(true, 2, "relevance"));
        // Any text but "" switches it on; the minimum lifts the maximum.
        let low = "enable = 'false'\nfanout_min = 3\nfanout_max = 1\nmode = ' Council '";
        assert_eq!(dispatch(low, &[]), is(true, 3, "council"));
        let unreadable = "enable = false\nfanout_min = 5\nfanout_max = 'x'\nmode = 'council'";
        assert_eq!(dispatch(unreadable, &[]), is(false, 2, "relevance"));
        let env = |widest, mode| {
            [
                ("MIOS_DISPATCH_FANOUT_MAX", widest),
                ("MIOS_DISPATCH_MODE", mode),
            ]
        };
        let wide = "fanout_min = 5\nfanout_max = 6\nmode = 'council'";
        assert_eq!(dispatch(wide, &env("'2'", "ALL")), is(true, 2, "all"));
        assert_eq!(dispatch(wide, &env("2.5", "")), is(true, 6, "relevance"));
        assert_eq!(dispatch(wide, &env("-4", "x")), is(true, 1, "x"));
    }

    fn with_slow_lanes() -> Arc<App> {
        let app = App::for_test(
            "[dispatch]\ncpu_lane_micro_model = 'small'\n",
            &[("MIOS_AGENT_PIPE_BACKEND", "http://localhost:8720/v1/")],
        );
        assert!(app.preset(EndpointHints {
            no_tool_choice: vec![],
            parallel_tools: vec![],
            kv_paging: vec![],
            cpu_lane: vec!["8510".into(), "8570".into()],
            batch_native: vec![],
        }));
        app
    }

    #[test]
    fn an_agent_runs_on_the_engine_it_has_and_a_local_slow_lane_gets_the_small_model() {
        let app = with_slow_lanes();
        let cfg = json!({"endpoint": "http://h:1/v1/", "model": "big", "engines": {
            "cpu": {"endpoint": "http://localhost:8510/v1/"},
            "igpu": {"endpoint": "http://node:8510/v1", "model": "m2"},
            "npu": {"model": "x"},
            "odd": {"endpoint": "/"},
        }});
        for (engine, ep, model) in [
            (None, "http://h:1/v1", "big"),
            (Some(""), "http://h:1/v1", "big"),
            (Some(" CPU "), "http://localhost:8510/v1", "small"),
            (Some("igpu"), "http://node:8510/v1", "m2"),
            (Some("npu"), "http://h:1/v1", "big"),
            (Some("odd"), "", "big"),
            (Some("none"), "http://h:1/v1", "big"),
        ] {
            let found = agent_binding(&app, &cfg, engine);
            assert_eq!(found, (ep.into(), model.into()), "{engine:?}");
        }
        let found = agent_binding(&app, &json!({}), None);
        assert_eq!(found, ("http://localhost:8720/v1".into(), String::new()));
        let slow = ["", "http://n:8510/v1", "http://n:8520"].map(|ep| is_slow_lane_ep(&app, ep));
        assert_eq!(slow, [false, true, false]);
    }

    #[test]
    fn skill_tags_are_the_role_the_lane_and_the_strengths() {
        let app = with_slow_lanes();
        let cfg = json!({"role": " Coder ", "lane": "gpu", "strengths": ["Web Research", "", 3, "coder"]});
        let tags = agent_skill_tags(&app, &cfg);
        assert_eq!(tags, ["3", "coder", "gpu", "web research"]);
    }

    #[test]
    fn memory_sizes_that_do_not_read_are_unknown() {
        let sizes = json!([null, "", 0, "8000.9", 12.7, "x", true, "inf", "nan", [1]]);
        let read: Vec<_> = sizes.as_array().unwrap().iter().map(opt_int_mb).collect();
        assert_eq!(read, [0, 0, 0, 8000, 12, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn only_whole_chrome_lines_are_removed() {
        for (text, left) in [
            ("", ""),
            ("> build · qwen3:8b\nhello\n", "hello"),
            ("a\n  plan·x/y\n\nb ", "a\n\n\nb"),
            ("a · b", "a · b"),
            ("no chrome ", "no chrome "),
            (
                "x\n> build · the answer is 4\n",
                "x\n> build · the answer is 4\n",
            ),
            ("  build · qw\n", ""),
        ] {
            assert_eq!(strip_agent_chrome(text), left, "{text:?}");
        }
    }

    #[test]
    fn the_contract_is_the_first_file_with_text_without_its_quotes() {
        let home = tempfile::tempdir().unwrap();
        let contract = || {
            let app = App::for_test("", &[("HOME", home.path().to_str().unwrap())]);
            agent_contract(&app)
        };
        let own = home.path().join(".config/mios");
        std::fs::create_dir_all(own.join("ai")).unwrap();
        std::fs::write(own.join("MiOS.md"), b"\xff\xfe rules").unwrap();
        let last = own.join("ai/agent-contract.md");
        std::fs::write(&last, "\n> note\n# Rules\n  > more\nBe exact.\n").unwrap();
        assert_eq!(contract(), "# Rules\nBe exact.");
        std::fs::write(own.join("MiOS.md"), "> only\r\n > quotes\r\n").unwrap();
        assert_eq!(contract(), "> only\n > quotes");
    }

    #[test]
    fn the_fast_path_takes_whole_sections_and_every_memory_verb() {
        let verbs = json!({
            "open_app": {"section": "Windows", "permission": "Write"},
            "list_windows": {"section": "Windows", "permission": "read"},
            "schedule_add": {"section": "Schedule", "permission": "write"},
            "open_url": {"section": "Web", "permission": "write"},
            "pc_type": {"section": "PC input"},
            "bare": {},
        });
        let sets = VerbSets::of(&verbs, &["recall"], "Windows", ["Schedule", "PC input"]);
        let names = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>().join(" ");
        let fast = "list_windows open_app pc_type recall schedule_add";
        assert_eq!(names(&sets.fastpath), fast);
        assert_eq!(names(&sets.os_control_action), "open_app");
        assert_eq!(names(&sets.launch_triggers), "open");
    }

    #[test]
    fn phrases_become_pattern_alternatives() {
        let app = App::for_test(
            "[routing]\nbrowser_action_verbs = ['Read', 'what is (it)']\n",
            &[],
        );
        let phrases = app.part::<RoutingPhrases>();
        assert_eq!(phrases.browser_action_alt, r"what is \(it\)|read");
        assert_eq!(phrases.compound_action_alt, "");
    }

    #[tokio::test]
    async fn a_reload_replaces_the_registry_and_drops_stale_peers() {
        let app = App::for_test(
            "[agents.one]\nendpoint = 'http://127.0.0.1:1/v1'\nmodel = 'm'\n",
            &[("MIOS_A2A_CLIENT_DISABLED", "1")],
        );
        let registry = app.part::<AgentRegistry>();
        registry.insert("before", json!({"lane": "gpu"}));
        registry.insert("a2a:gone", json!({"lane": "gpu"}));
        let gone = json!({"url": "http://127.0.0.1:1"});
        let peers = app.part::<A2aPeers>();
        peers.lock().peers.insert("gone".into(), gone);
        let out = reload_membership(&app, "test").await;
        assert_eq!(out, json!({"reason": "test", "agents": 1, "a2a_peers": 0}));
        assert_eq!(registry.all().keys().collect::<Vec<_>>(), ["one"]);
        let started = app.part::<AgentCatalog>().rendered.clone();
        assert!(started.contains("before") && !started.contains("gone"));
        assert!(peers.lock().peers.is_empty());
    }

    #[tokio::test]
    async fn a_reload_that_cannot_read_the_agents_keeps_them_and_still_refreshes_the_peers() {
        let app = App::for_test(
            "[agents.one]\nendpoint = 'http://127.0.0.1:1/v1'\ntimeout_s = 'soon'\n",
            &[
                ("MIOS_A2A_CLIENT_DISABLED", "1"),
                ("MIOS_CATALOG_FAIL_MODE", "fail"),
            ],
        );
        let registry = app.part::<AgentRegistry>();
        registry.insert("kept", json!({}));
        let peers = app.part::<A2aPeers>();
        peers.lock().peers.insert("gone".into(), json!({}));
        let out = reload_membership(&app, "test").await;
        assert!(out.get("agents").is_none() && out["agents_error"].is_string());
        assert_eq!(out["a2a_peers"], 0);
        assert!(registry.get("kept").is_some());
    }
}
