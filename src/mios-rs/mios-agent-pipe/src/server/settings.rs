// AI-hint: Every constant the gateway reads once at start from the environment, mios.toml or its own prompt texts, as one Settings part.
// AI-related: usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/kernel/config.rs, usr/share/mios/mios.toml
use crate::{
    app::{App, Part},
    db,
    kernel::config::{
        self, cfg_num, dispatch_num, effective_env, env_set, env_str, is_on, toml_section, Config,
        Setting,
    },
    memory::pg,
    py,
    routing::codemode,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use regex::Regex;
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

/// A fixed list of names.
pub type Words = &'static [&'static str];

/// What the gateway reads once, when it starts. `kernel::config::Config` holds the rest.
pub struct Settings {
    // Web research
    pub web_concurrency: i64,
    pub web_dispatch_jitter_s: f64,
    pub web_research_enabled: bool,
    pub web_research_passes: i64,
    pub web_research_results: i64,
    pub web_research_fanout: i64,
    pub web_research_fetch_n: i64,
    pub web_research_fetch_chars: i64,
    pub web_research_block_chars: i64,
    pub web_research_search_timeout: f64,
    pub web_research_fetch_timeout: f64,
    pub web_research_crawl_fallback: bool,
    pub web_research_min_chars: i64,
    pub web_research_crawl_timeout: f64,
    pub web_research_crawl_max: i64,
    pub web_research_use_news_category: bool,
    pub web_research_time_range: String,
    pub web_research_recency_range: String,
    pub web_research_max_attempts: i64,
    pub judge_model: String,
    pub judge_endpoint: String,
    pub web_enrich_verbs: Words,
    pub max_sources: i64,
    pub sources_registry_cap: i64,

    // Tracing and what a client sees of a turn
    pub trace_enable: bool,
    pub trace_max_traces: i64,
    pub trace_max_spans: i64,
    pub debug_enable: bool,
    pub otel_enable: bool,
    pub otel_endpoint: String,
    pub surface_default: String,
    /// "auto", "on" or true
    pub debug_headings: Value,

    // Lanes and their tool lists
    pub catalog_fail_mode: String,
    pub healthgate_connect_timeout: f64,
    pub healthgate_read_timeout: f64,
    pub node_liveness_ttl_s: f64,
    pub node_liveness_connect_s: f64,
    pub slow_lanes: BTreeSet<String>,
    pub slow_lane_block_chars: i64,
    pub deepen_lanes: BTreeSet<String>,
    pub lane_tool_cap: BTreeMap<String, i64>,
    pub slow_lane_tool_cap: i64,
    pub default_tool_cap: i64,
    pub offload_engines: Words,
    pub dispatch_offload_cpu: bool,
    pub cpu_lane_micro_model: String,

    // Fan-out: councils, swarms and the task graph
    pub dag_node_max_tokens: i64,
    pub dag_node_slow_max_tokens: i64,
    pub dag_node_retry: i64,
    pub dag_node_deadline_s: f64,
    pub dag_node_deadline_slow_s: f64,
    pub dag_replan_max: i64,
    pub dag_empty_native_fallback: bool,
    pub swarm_deepen_enabled: bool,
    pub swarm_saturate: bool,
    pub deepen_max_iters: i64,
    pub deepen_deadline_s: f64,
    pub deepen_web_timeout_s: f64,
    pub deepen_fetch: bool,
    pub deepen_early_exit: bool,
    pub deepen_judge_timeout_s: f64,
    pub council_max_default: i64,
    pub council_default: bool,
    pub council_tools: bool,
    pub council_beside_answer: bool,
    pub swarm_max_width: i64,
    pub swarm_max_cpu_nodes: i64,
    pub swarm_trust_atomic: bool,
    pub swarm_decompose_default: bool,
    pub swarm_decompose_min_words: i64,
    pub swarm_model: String,
    pub effort_default: String,
    pub max_dispatch_depth: i64,
    pub refine_chat_chars: Option<i64>,
    pub refine_dispatch_chars: Option<i64>,
    pub refine_promote_chars: Option<i64>,
    pub refine_dispatch_arg_max_words: Option<i64>,
    pub planner_short_prompt_chars: Option<i64>,
    pub planner_short_prompt_words: Option<i64>,
    pub kernel_route: bool,
    pub kernel_dispatch: bool,

    // Admission, priorities and time limits
    pub agent_concurrency: i64,
    pub global_dispatch_concurrency: i64,
    pub endpoint_concurrency: i64,
    pub priority_queue_enable: bool,
    pub priority_starvation_s: f64,
    pub multiblade_enable: bool,
    pub tenant_quota_enable: bool,
    pub tenant_max_concurrency: i64,
    pub admit_enable: bool,
    pub admit_load_ceil: f64,
    pub admit_mem_pct: f64,
    pub admit_max_wait: f64,
    pub slo_shed_enable: bool,
    pub slo_interactive_budget_s: f64,
    pub slo_best_effort_budget_s: f64,
    pub slo_default_priority: f64,
    pub slo_interactive_priority: f64,
    pub auto_prio_words: &'static [(&'static str, f64)],
    pub autonomous_priority: f64,
    pub llm_num_predict_cap: i64,
    pub llm_num_predict_cap_cpu: i64,
    pub turn_deadline_s: f64,
    pub request_cancel_enable: bool,
    pub request_cancel_poll_s: f64,
    pub runaway_reap_enable: bool,
    pub vram_budget_mb: i64,
    pub vram_turn_headroom_mb: i64,
    pub vram_coload_enable: bool,
    pub vram_coload_reserve_mb: i64,
    pub vram_coload_est_mb: i64,

    // Model-server caches, time slices, batches and cost
    pub kv_paging_enable: bool,
    pub kv_paging_slot: i64,
    pub kv_paging_timeout: f64,
    pub kv_fork_enable: bool,
    pub kv_fork_max_branches: i64,
    pub kv_gc_enable: bool,
    pub kv_gc_interval_s: f64,
    pub kv_gc_ttl_s: f64,
    pub kv_gc_max_bytes: i64,
    pub kv_slots_dir: String,
    pub rr_enable: bool,
    pub rr_quantum_s: f64,
    pub rr_slice_tokens: i64,
    pub rr_slice_timeout: f64,
    pub batch_enable: bool,
    pub batch_interval_s: f64,
    pub batch_max_size: i64,
    pub smartroute_enable: bool,
    pub smartroute_budget: f64,
    pub cost_accounting_enable: bool,
    pub cost_budget_usd: f64,
    pub cost_gpu_watts: f64,
    pub cost_usd_per_kwh: f64,
    pub cost_remote_usd_per_mtok: f64,

    // Tools given to a model
    pub read_tool_enrich_enabled: bool,
    pub read_tool_enrich_max: i64,
    pub read_tool_enrich_timeout: f64,
    pub read_tool_enrich_chars: i64,
    pub aci_max_lines: i64,
    pub aci_head_frac: f64,
    pub code_mode_enable: bool,
    pub code_mode_heavy_only: bool,
    pub secondary_tool_loop: bool,
    pub secondary_tool_max_iters: i64,
    pub secondary_replan_max: i64,
    pub auto_force_tool: bool,
    pub worker_tools_enable: bool,
    pub worker_tools_scope: String,
    pub worker_tool_ctx: i64,
    pub worker_tool_ctx_slow: i64,
    pub worker_tool_ctx_max: i64,
    pub child_tool_select: bool,
    pub child_tool_floor: i64,
    pub ctx_fit: bool,
    pub stable_prefix: bool,
    pub stable_prefix_tail: i64,
    pub stable_prefix_hint: bool,
    pub tool_rerank: bool,
    pub rerank_fanout: i64,
    pub rerank_min_k: i64,
    pub rerank_rrf_k: i64,
    pub rerank_mmr_lambda: f64,
    pub rerank_skip_margin: f64,
    pub bm25_k1: f64,
    pub bm25_b: f64,
    pub priority_fallback_scores: Vec<f64>,
    pub tool_priority_core_first: bool,
    pub verb_embed_model: String,
    pub verb_embed_url: String,
    pub embed_fail_log_interval: f64,
    pub daemon_diagnose_enable: bool,
    pub daemon_diagnose_endpoint: String,
    pub daemon_diagnose_model: String,
    /// Where the seeded skills are kept
    pub cap_skills_dir: String,
    pub skills_enabled: bool,
    pub skills_min_length: i64,
    pub skills_max_length: i64,
    pub skills_min_support: i64,
    pub skills_window_hours: i64,
    pub skills_auto_promote_threshold: f64,
    pub skills_episodic_dir: String,
    pub skills_episodic_enabled: bool,

    // Control of the desktop
    /// The catalog sections whose verbs may skip the planner; so are the next two.
    pub os_control_section: String,
    pub schedule_section: String,
    pub pc_input_section: String,
    pub memory_verbs: Words,
    pub os_control_retry_attempts: i64,
    pub os_control_retry_settle_s: f64,
    pub os_control_launch_verify_s: f64,
    pub os_control_launch_poll_s: f64,
    pub os_control_enum_retry: i64,
    pub os_control_enum_retry_settle_s: f64,
    pub os_control_enum_timeout_s: f64,
    pub os_control_reply_max_tokens: i64,
    pub local_state_fastpath: bool,
    pub launcher_sock: String,
    pub vision_enable: bool,
    pub vision_model: String,
    pub vision_endpoint: String,
    pub cua_enable: bool,
    pub cua_max_steps: i64,
    pub hidpi_scale_factor: f64,

    // The tool loop that answers directly
    pub native_loop_enable: bool,
    pub native_loop_capability_grounding: bool,
    pub native_loop_timeout_s: i64,
    pub native_loop_stream_tokens: bool,
    pub native_loop_stream_chunk: i64,
    pub native_loop_stream_delay_ms: i64,
    pub native_loop_tool_cap: i64,
    pub native_loop_breadth_guidance: bool,
    pub native_loop_persistence: bool,
    pub native_loop_reflection: bool,
    pub native_loop_recency_defaults: bool,
    pub native_loop_recency_fanout: i64,
    pub native_loop_recency_range: String,
    pub native_loop_query_reformulate: bool,
    pub native_loop_date_in_query: bool,
    pub native_loop_date_anchor: bool,
    pub native_loop_math_hint: bool,
    pub critic_refine_enabled: bool,
    pub critic_refine_max: i64,
    pub critic_refine_min_chars: i64,
    /// Abbreviations that do not end a sentence; None keeps the built-in ones.
    pub verity_abbreviations: Option<Vec<String>>,

    // Knowledge and memory
    pub emb_model: String,
    pub emb_version: String,
    pub scratchpad_persist: bool,
    pub rag_enabled: bool,
    pub rag_bin: String,
    pub rag_k: i64,
    pub knowledge_rag_hybrid: bool,
    pub knowledge_rag_rerank: bool,
    pub knowledge_store_enabled: bool,
    pub knowledge_store_gate_unsatisfied: bool,
    pub knowledge_store_skip_volatile: bool,
    pub knowledge_table: String,
    pub knowledge_answer_max: i64,
    pub knowledge_recall_enabled: bool,
    pub knowledge_recall_k: i64,
    pub knowledge_recall_candidates: i64,
    pub knowledge_recall_min_score: f64,
    pub knowledge_recall_strict_score: f64,
    pub knowledge_recall_pref_min_score: f64,
    pub knowledge_recall_halflife_days: f64,
    pub knowledge_rank_outcome: f64,
    pub knowledge_rank_hot: f64,
    pub knowledge_rank_access: f64,
    pub knowledge_rank_age: f64,
    pub knowledge_hot_threshold: i64,
    pub knowledge_evict_enable: bool,
    pub knowledge_evict_dryrun: bool,
    pub knowledge_evict_interval_s: i64,
    pub knowledge_evict_ttl_days: i64,
    pub knowledge_evict_max_rows: i64,
    pub knowledge_evict_min_access: i64,
    pub knowledge_evict_batch: i64,
    pub knowledge_url_re: Regex,
    /// A question with one of these words is about the person's own things.
    pub recall_possessive_re: Regex,
    pub agent_memory_recall_enabled: bool,
    pub agent_memory_table: String,
    pub agent_memory_recall_k: i64,
    pub agent_memory_recall_min_score: f64,

    // Who may call, and what a call may do
    /// The key sent to the backend; authn owns where it may go.
    pub backend_key: String,
    pub api_require_auth: bool,
    pub caller_keys_path: String,
    pub auth_gated_prefixes: Words,
    pub auth_open_paths: Words,
    pub db_url: String,
    pub db_ns: String,
    pub db_db: String,
    /// An Authorization value
    pub db_auth: String,
    pub passport_enable: bool,
    pub passport_algo: String,
    pub passport_key_dir: String,
    pub passport_agent_name: String,
    pub passport_verify_on_read: bool,
    pub audit_chain_enable: bool,
    pub sandbox_enforce: bool,
    pub sandbox_self_confined: Words,
    pub high_privilege_curated: Words,
    pub high_privilege_verbs: BTreeSet<String>,
    pub taint_verbs: BTreeSet<String>,
    pub text_view_taint_prefixes: Option<Vec<String>>,
    pub internal_tld_suffixes: Option<Vec<String>>,
    pub provenance_taint_enable: bool,
    pub rule_of_two_mode: String,
    pub quarantine_mode: String,
    pub hitl_enable: bool,
    pub hitl_mode: String,
    pub hitl_scope: BTreeSet<String>,
    pub ask_to_run_enable: bool,
    pub ask_to_run_ttl_s: i64,
    pub ask_clarify_enable: bool,
    pub ask_clarify_judge_enable: bool,
    pub dispatch_dedup: bool,
    pub offline_enforce: bool,

    // Other MiOS machines
    pub route_on_card_skills: bool,
    pub a2a_council: bool,
    pub a2a_self_id: String,
    pub a2a_peer_registry_paths: Vec<PathBuf>,
    pub membership_watch_enable: bool,
    pub membership_watch_interval_s: i64,
    pub membership_watch_paths: Vec<PathBuf>,
    pub reputation_flush_s: f64,

    // What this service calls itself
    pub app_title: &'static str,
    pub app_version: &'static str,
    pub app_description: &'static str,

    // What every agent is told
    /// The first of these that holds text is the contract every agent gets.
    pub agent_contract_paths: Vec<PathBuf>,
    pub role_system_dir: &'static str,
    pub polish_system: &'static str,
    pub reflect_system: &'static str,
    /// The agent roster follows it.
    pub swarm_system_head: &'static str,
    pub local_state_system: &'static str,
    pub native_loop_breadth_prose: &'static str,
    pub native_loop_persistence_prose: &'static str,
    pub native_loop_reflection_prose: &'static str,
    problems: Vec<String>,
}

impl Settings {
    /// Err when a value is set to something that does not read. Call it once before serving.
    pub fn check(&self) -> Result<(), String> {
        if self.problems.is_empty() {
            return Ok(());
        }
        Err(self.problems.join("\n"))
    }
}

const AUTO_PRIO_WORDS: &[(&str, f64)] = &[
    ("low", 1.0),
    ("normal", 5.0),
    ("medium", 5.0),
    ("high", 9.0),
];

/// The verbs that always count as powerful; mios.toml only adds to them.
const HIGH_PRIVILEGE_CURATED: Words = &[
    "agent_route",
    "container_restart",
    "document",
    "file_edit",
    "flatpak_install",
    "flatpak_uninstall",
    "flatpak_upgrade",
    "linux_input",
    "maximize_window",
    "memory",
    "minimize_window",
    "pc_click",
    "pc_key",
    "pc_type",
    "pkg",
    "position_window",
    "powershell_run",
    "resize_window",
    "restore_window",
    "run_code",
    "service_restart",
    "text_create",
    "text_insert",
    "text_str_replace",
    "window_op",
    "windows_input",
    "winget_install",
    "winget_uninstall",
    "winget_upgrade",
];

// ---- readers ---------------------------------------------------------------------------------

/// Reads values that must be right when they are set: a bad one is kept as a problem and the server does not start.
struct Reader<'a> {
    app: &'a App,
    problems: RefCell<Vec<String>>,
}

impl Reader<'_> {
    /// An empty variable counts as unset, but `''` does not: that is how an EnvironmentFile says "nothing".
    fn is_set(&self, key: &str) -> bool {
        self.app.env().get(key).is_some_and(|raw| !raw.is_empty())
    }

    /// Not named `env`: the gate takes `.env("NAME", ..)` for a name handed to a child process.
    fn var(&self, key: &str, default: &str) -> String {
        if !self.is_set(key) {
            return default.to_owned();
        }
        env_str(self.app, key, default)
    }

    fn set(&self, key: &str) -> Option<String> {
        env_set(self.app, key)
    }

    fn cast<T: Setting>(&self, name: &str, value: &Value, default: T) -> T {
        T::cast(value).unwrap_or_else(|| {
            self.problems
                .borrow_mut()
                .push(format!("{name} is not a number"));
            default
        })
    }

    /// The variable; `default` only when it is unset.
    fn num<T: Setting>(&self, key: &str, default: T) -> T {
        if !self.is_set(key) {
            return default;
        }
        self.cast(key, &self.var(key, "").into(), default)
    }

    /// The variable; `default` when it is unset or holds nothing.
    fn num_or<T: Setting>(&self, key: &str, default: T) -> T {
        match self.set(key) {
            Some(text) => self.cast(key, &text.into(), default),
            None => default,
        }
    }

    /// The variable, `table[key]` only when it is unset, `default` when that is empty. Both are read as text, so 3.0
    /// is no whole number.
    fn num_of<T: Setting>(&self, table: &Value, env: &str, key: &str, default: T) -> T {
        let text = self.text_unset(table, env, key, "");
        if text.is_empty() {
            return default;
        }
        self.cast(env, &text.into(), default)
    }

    /// The variable unless it is empty, else `table[key]`.
    fn first(&self, table: &Value, env: &str, key: &str) -> Option<Value> {
        self.set(env)
            .map(Value::String)
            .or_else(|| table.get(key).cloned())
    }

    fn first_num<T: Setting>(&self, table: &Value, env: &str, key: &str, default: T) -> T {
        match self.first(table, env, key) {
            Some(value) => self.cast(env, &value, default),
            None => default,
        }
    }

    fn table_num<T: Setting>(&self, table: &Value, key: &str, default: T) -> T {
        match table.get(key) {
            Some(value) => self.cast(key, value, default),
            None => default,
        }
    }

    /// `table[key]`, where 0 and "" also mean `default`.
    fn amount(&self, table: &Value, key: &str, default: f64) -> f64 {
        match table.get(key).filter(|value| py::truthy(value)) {
            Some(value) => self.cast(key, value, default),
            None => default,
        }
    }

    fn optional(&self, table: &Value, key: &str) -> Option<i64> {
        let value = table.get(key).filter(|value| !value.is_null())?;
        Some(self.cast(key, value, 0))
    }

    /// The variable unless it is empty, else `table[key]`, else `default`.
    fn text(&self, table: &Value, env: &str, key: &str, default: &str) -> String {
        self.first(table, env, key)
            .map_or_else(|| default.to_owned(), |value| py::str(&value))
    }

    /// As `text`, but a variable set to nothing gives nothing.
    fn text_unset(&self, table: &Value, env: &str, key: &str, default: &str) -> String {
        if self.is_set(env) {
            return self.var(env, "");
        }
        table.get(key).map_or_else(|| default.to_owned(), py::str)
    }

    /// On unless the variable says false, 0 or no, exactly.
    fn enabled(&self, key: &str) -> bool {
        !matches!(
            self.var(key, "true").to_lowercase().as_str(),
            "false" | "0" | "no"
        )
    }

    fn rag_switch(&self, env: &str, table: &Value, key: &str) -> bool {
        if self.is_set(env) {
            return !no(&self.var(env, ""));
        }
        py::truthy(&table[key])
    }
}

fn mode(text: &str) -> String {
    text.trim().to_lowercase()
}

fn yes(text: &str) -> bool {
    matches!(mode(text).as_str(), "1" | "true" | "yes")
}

fn no(text: &str) -> bool {
    matches!(mode(text).as_str(), "0" | "false" | "no")
}

fn off(text: &str) -> bool {
    matches!(mode(text).as_str(), "0" | "false" | "no" | "off" | "")
}

fn url(text: &str) -> String {
    text.trim_end_matches('/').to_owned()
}

/// `table[key] or None`, as text.
fn filled(table: &Value, key: &str) -> Option<String> {
    table
        .get(key)
        .filter(|value| py::truthy(value))
        .map(py::str)
}

fn rows<'a>(table: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    table.get(key)?.as_array().filter(|rows| !rows.is_empty())
}

fn texts(table: &Value, key: &str) -> Option<Vec<String>> {
    Some(rows(table, key)?.iter().map(py::str).collect())
}

fn words(text: &str) -> BTreeSet<String> {
    text.split(',')
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// The processors that are online, whether or not this process may use all of them.
fn online_cpus() -> Option<i64> {
    let count = |text: &str| {
        text.trim().split(',').try_fold(0, |sum, range| {
            let (first, last) = range.split_once('-').unwrap_or((range, range));
            Some(sum + last.parse::<i64>().ok()? - first.parse::<i64>().ok()? + 1)
        })
    };
    std::fs::read_to_string("/sys/devices/system/cpu/online")
        .ok()
        .and_then(|text| count(&text))
        .or_else(|| {
            let usable = std::thread::available_parallelism().ok()?;
            i64::try_from(usable.get()).ok()
        })
}

// ---- values with a rule of their own ---------------------------------------------------------

/// `igpu:15,mobile:15`; an entry that does not read is left out.
fn lane_caps(text: &str) -> BTreeMap<String, i64> {
    text.split(',')
        .filter_map(|entry| {
            let (lane, cap) = entry.split_once(':')?;
            Some((mode(lane), py::int(&cap.into())?))
        })
        .collect()
}

fn autonomous_priority(r: &Reader, dispatch: &Value) -> f64 {
    let raw = r
        .first(dispatch, "MIOS_AUTONOMOUS_PRIORITY", "autonomous_priority")
        .unwrap_or_else(|| "low".into());
    py::float(&raw).unwrap_or_else(|| {
        let word = mode(&py::str(&raw));
        AUTO_PRIO_WORDS
            .iter()
            .find(|(name, _)| *name == word)
            .map_or(1.0, |(_, priority)| *priority)
    })
}

/// Any of `[routing].recall_possessives`, or of the words a launch target may begin with, longest first.
fn possessive(app: &App) -> Regex {
    let routing = config::section(&config::effective(app), "routing");
    let list = |key: &str| {
        let words: BTreeSet<String> = rows(&routing, key)
            .into_iter()
            .flatten()
            .map(|word| mode(&py::str(word)))
            .filter(|word| !word.is_empty())
            .collect();
        let mut words: Vec<String> = words.into_iter().collect();
        words.sort_by_key(|word| std::cmp::Reverse(py::len(word)));
        let words: Vec<String> = words.iter().map(|word| regex::escape(word)).collect();
        words.join("|")
    };
    let named = Some(list("recall_possessives")).filter(|words| !words.is_empty());
    let words = named.unwrap_or_else(|| list("launch_target_lead_phrases"));
    pattern(&format!(r"(?i)\b({words})\b"))
}

/// `API_SERVER_KEY=` in the text of an EnvironmentFile.
fn server_key(text: &str) -> Option<String> {
    let value = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("API_SERVER_KEY="))?;
    Some(value.trim().trim_matches('"').to_owned())
}

fn backend_key(r: &Reader) -> String {
    let named = r.var("MIOS_AGENT_PIPE_BACKEND_KEY", "").trim().to_owned();
    if !named.is_empty() {
        return named;
    }
    std::fs::read_to_string("/etc/mios/hermes/api.env")
        .ok()
        .and_then(|text| server_key(&text))
        .unwrap_or_default()
}

/// `base` and the names `table[key]` adds.
fn with_added(base: &[&str], table: &Value, key: &str) -> BTreeSet<String> {
    let added = rows(table, key).into_iter().flatten();
    base.iter()
        .map(|name| (*name).to_owned())
        .chain(
            added
                .filter(|name| !name.is_null())
                .map(|name| py::str(name).trim().to_owned()),
        )
        .filter(|name| !name.is_empty())
        .collect()
}

impl Part for Settings {
    fn build(app: &App) -> Self {
        let config = app.part::<Config>();
        let r = Reader {
            app,
            problems: RefCell::default(),
        };
        let table = |name: &str| toml_section(app, name);
        let (a2a, aci, admission, agent_pipe) = (
            table("a2a"),
            table("aci"),
            table("admission"),
            table("agent_pipe"),
        );
        let (ai, audit, code_mode, computer_use) = (
            table("ai"),
            table("audit"),
            table("code_mode"),
            table("computer_use"),
        );
        let (cost, hitl, knowledge) = (table("cost"), table("hitl"), table("knowledge"));
        let (planner, refine, security) = (table("planner"), table("refine"), table("security"));
        let (slo, telemetry, web, worker_tools) = (
            table("slo"),
            table("observability"),
            table("web_research"),
            table("worker_tools"),
        );
        // `dispatch` has its `$` references replaced and `d` has not.
        let (dispatch, d) = (table("dispatch"), &config.dispatch);
        let hop_budget = r.table_num(d, "default_hop_budget", 2);

        let light_v1 = format!("{}/v1", config.light_base);
        let daemon_model = r.var("MIOS_DAEMON_MODEL", &config.stack_model);
        let daemon_endpoint = r.var("MIOS_DAEMON_ENDPOINT", &light_v1);
        let otel_configured = filled(&telemetry, "otel_endpoint")
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty() && !text.contains("${"));
        let db_url = db::resolve_db_url(app).unwrap_or_else(|error| {
            r.problems.borrow_mut().push(error.to_string());
            String::new()
        });
        // Without a port in the variable the files name it, and where they contradict each other none is found.
        if app.test_toml().is_none() && effective_env(app, "MIOS_PORTS_PGVECTOR").is_empty() {
            if let Err(error) = pg::dsn(app) {
                r.problems
                    .borrow_mut()
                    .push(format!("no sign-in to the database: {error}"));
            }
        }
        let cpus = online_cpus();
        let high_privilege = with_added(
            HIGH_PRIVILEGE_CURATED,
            &security,
            "firewall_high_privilege_verbs",
        );
        let home = app
            .env()
            .get("HOME")
            .map(PathBuf::from)
            .or_else(std::env::home_dir)
            .unwrap_or_else(|| "/".into());
        let peer_paths: Vec<PathBuf> = vec![
            "/usr/share/mios/ai/v1/a2a-peers.json".into(),
            "/etc/mios/ai/v1/a2a-peers.json".into(),
            home.join(".config/mios/ai/v1/a2a-peers.json"),
        ];

        let mut settings = Settings {
            web_concurrency: r.num("MIOS_WEB_CONCURRENCY", 3),
            web_dispatch_jitter_s: r.num("MIOS_WEB_DISPATCH_JITTER_S", 0.15),
            web_research_enabled: r.enabled("MIOS_WEB_RESEARCH_ENABLED"),
            web_research_passes: cfg_num(app, &web, "MIOS_WEB_RESEARCH_PASSES", "passes", 4).max(1),
            web_research_results: r.num("MIOS_WEB_RESEARCH_RESULTS", 8),
            web_research_fanout: r.cast(
                "MIOS_WEB_RESEARCH_FANOUT",
                &r.var("MIOS_WEB_RESEARCH_FANOUT", &r.var("MIOS_WEB_FANOUT", "3"))
                    .into(),
                3,
            ),
            web_research_fetch_n: r.num("MIOS_WEB_RESEARCH_FETCH_N", 5),
            web_research_fetch_chars: r.num("MIOS_WEB_RESEARCH_FETCH_CHARS", 3000),
            web_research_block_chars: r.num("MIOS_WEB_RESEARCH_BLOCK_CHARS", 1200),
            web_research_search_timeout: r.num("MIOS_WEB_RESEARCH_SEARCH_TIMEOUT_S", 30.0),
            web_research_fetch_timeout: r.num("MIOS_WEB_RESEARCH_FETCH_TIMEOUT_S", 12.0),
            web_research_crawl_fallback: r.enabled("MIOS_WEB_RESEARCH_CRAWL_FALLBACK"),
            web_research_min_chars: r.num("MIOS_WEB_RESEARCH_MIN_CHARS", 300),
            web_research_crawl_timeout: cfg_num(
                app,
                &web,
                "MIOS_WEB_RESEARCH_CRAWL_TIMEOUT_S",
                "crawl_timeout_s",
                45.0,
            ),
            web_research_crawl_max: r.num("MIOS_WEB_RESEARCH_CRAWL_MAX", 6),
            web_research_use_news_category: r.enabled("MIOS_WEB_RESEARCH_USE_NEWS_CATEGORY"),
            web_research_time_range: r.var("MIOS_WEB_RESEARCH_TIME_RANGE", "").trim().to_owned(),
            web_research_recency_range: r
                .set("MIOS_WEB_RESEARCH_RECENCY_RANGE")
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
                .or_else(|| filled(&web, "recency_range"))
                .unwrap_or_else(|| "month".into()),
            web_research_max_attempts: cfg_num(
                app,
                &web,
                "MIOS_WEB_RESEARCH_MAX_ATTEMPTS",
                "max_attempts",
                5,
            )
            .max(1),
            judge_model: r.var("MIOS_WEB_RESEARCH_JUDGE_MODEL", &daemon_model),
            judge_endpoint: url(&r.var("MIOS_WEB_RESEARCH_JUDGE_ENDPOINT", &daemon_endpoint)),
            web_enrich_verbs: &["web_search", "web_extract", "crawl"],
            max_sources: dispatch_num(app, "MIOS_MAX_SOURCES", "max_sources", 8),
            sources_registry_cap: dispatch_num(
                app,
                "MIOS_SOURCES_REGISTRY_CAP",
                "sources_registry_cap",
                64,
            ),
            trace_enable: !off(&r.var("MIOS_TRACE_ENABLE", "1")),
            trace_max_traces: r.num_or("MIOS_TRACE_MAX_TRACES", 256),
            trace_max_spans: r.num_or("MIOS_TRACE_MAX_SPANS_PER_TRACE", 128),
            debug_enable: !off(&r.text(&telemetry, "MIOS_DEBUG_ENABLE", "debug", "true")),
            otel_enable: !off(&r.text(&telemetry, "MIOS_OTEL_ENABLE", "otel_enable", "false")),
            otel_endpoint: r
                .set("MIOS_OTEL_ENDPOINT")
                .or(otel_configured)
                .unwrap_or_else(|| {
                    format!(
                        "http://localhost:{}",
                        r.var("MIOS_PORTS_OTELCOL_OTLP", "8575")
                    )
                })
                .trim()
                .to_owned(),
            surface_default: mode(&r.text(
                &telemetry,
                "MIOS_SURFACE_DEFAULT",
                "surface_default",
                "clean",
            )),
            debug_headings: telemetry
                .get("debug_headings")
                .cloned()
                .unwrap_or_else(|| "auto".into()),
            catalog_fail_mode: mode(&r.var("MIOS_CATALOG_FAIL_MODE", "warn")),
            healthgate_connect_timeout: r.num("MIOS_AGENT_HEALTHGATE_CONNECT_S", 6.0),
            healthgate_read_timeout: r.num("MIOS_AGENT_HEALTHGATE_READ_S", 120.0),
            node_liveness_ttl_s: r.num("MIOS_NODE_LIVENESS_TTL_S", 45.0),
            node_liveness_connect_s: r.num("MIOS_NODE_LIVENESS_CONNECT_S", 6.0),
            slow_lanes: words(&r.var("MIOS_SLOW_LANES", "igpu,mobile,accelerator,cpu")),
            slow_lane_block_chars: r.num("MIOS_SLOW_LANE_BLOCK_CHARS", 1500),
            deepen_lanes: words(&r.text_unset(
                &dispatch,
                "MIOS_DEEPEN_LANES",
                "deepen_lanes",
                "gpu,accelerator",
            )),
            lane_tool_cap: lane_caps(&r.text(
                &dispatch,
                "MIOS_LANE_TOOL_CAP",
                "lane_tool_cap",
                "igpu:15,mobile:15",
            )),
            slow_lane_tool_cap: r.num_of(
                &dispatch,
                "MIOS_SLOW_LANE_TOOL_CAP",
                "slow_lane_tool_cap",
                12,
            ),
            default_tool_cap: r.num_of(&dispatch, "MIOS_DEFAULT_TOOL_CAP", "default_tool_cap", 24),
            offload_engines: &["cpu", "igpu", "accelerator"],
            dispatch_offload_cpu: yes(&r.text(
                d,
                "MIOS_DISPATCH_OFFLOAD_CPU",
                "offload_cpu",
                "false",
            )),
            cpu_lane_micro_model: r.text(
                d,
                "MIOS_CPU_LANE_MICRO_MODEL",
                "cpu_lane_micro_model",
                "granite4.1:8b",
            ),
            dag_node_max_tokens: dispatch_num(
                app,
                "MIOS_DAG_NODE_MAX_TOKENS",
                "dag_node_max_tokens",
                800,
            ),
            dag_node_slow_max_tokens: dispatch_num(
                app,
                "MIOS_DAG_NODE_SLOW_MAX_TOKENS",
                "dag_node_slow_max_tokens",
                350,
            ),
            dag_node_retry: dispatch_num(app, "MIOS_DAG_NODE_RETRY", "dag_node_retry", 1),
            dag_node_deadline_s: dispatch_num(
                app,
                "MIOS_DAG_NODE_DEADLINE_S",
                "dag_node_deadline_s",
                75.0,
            ),
            dag_node_deadline_slow_s: dispatch_num(
                app,
                "MIOS_DAG_NODE_DEADLINE_SLOW_S",
                "dag_node_deadline_slow_s",
                150.0,
            ),
            dag_replan_max: r.num_or("MIOS_DAG_REPLAN_MAX", 1),
            dag_empty_native_fallback: !no(&r.text_unset(
                &dispatch,
                "MIOS_DAG_EMPTY_NATIVE_FALLBACK",
                "dag_empty_native_fallback",
                "true",
            )),
            swarm_deepen_enabled: !no(&r.text_unset(
                d,
                "MIOS_SWARM_DEEPEN",
                "deepen_enabled",
                "true",
            )),
            swarm_saturate: !no(&r.text_unset(d, "MIOS_SWARM_SATURATE", "swarm_saturate", "true")),
            deepen_max_iters: dispatch_num(app, "MIOS_SWARM_DEEPEN_ITERS", "deepen_iters", 12),
            deepen_deadline_s: dispatch_num(
                app,
                "MIOS_SWARM_DEEPEN_DEADLINE_S",
                "deepen_deadline_s",
                120.0,
            ),
            deepen_web_timeout_s: dispatch_num(
                app,
                "MIOS_SWARM_DEEPEN_WEB_S",
                "deepen_web_timeout_s",
                20.0,
            ),
            deepen_fetch: !no(&r.text_unset(d, "MIOS_SWARM_DEEPEN_FETCH", "deepen_fetch", "true")),
            deepen_early_exit: !matches!(
                mode(&r.text_unset(
                    d,
                    "MIOS_SWARM_DEEPEN_EARLY_EXIT",
                    "deepen_early_exit",
                    "false"
                ))
                .as_str(),
                "0" | "false" | "no" | ""
            ),
            deepen_judge_timeout_s: dispatch_num(
                app,
                "MIOS_SWARM_DEEPEN_JUDGE_S",
                "deepen_judge_timeout_s",
                6.0,
            ),
            council_max_default: dispatch_num(app, "MIOS_COUNCIL_MAX", "council_max", 4),
            council_default: !no(&r.text_unset(
                &dispatch,
                "MIOS_COUNCIL_DEFAULT",
                "council_default",
                "true",
            )),
            council_tools: dispatch_num(app, "MIOS_DISPATCH_COUNCIL_TOOLS", "council_tools", false),
            council_beside_answer: dispatch_num(
                app,
                "MIOS_DISPATCH_COUNCIL_BESIDE_ANSWER",
                "council_beside_answer",
                false,
            ),
            swarm_max_width: dispatch_num(app, "MIOS_SWARM_MAX_WIDTH", "swarm_max_width", 6),
            swarm_max_cpu_nodes: dispatch_num(
                app,
                "MIOS_SWARM_MAX_CPU_NODES",
                "swarm_max_cpu_nodes",
                2,
            ),
            swarm_trust_atomic: !no(&r.text_unset(
                &dispatch,
                "MIOS_SWARM_TRUST_ATOMIC",
                "swarm_trust_atomic",
                "true",
            )),
            swarm_decompose_default: r.enabled("MIOS_SWARM_DECOMPOSE_DEFAULT"),
            swarm_decompose_min_words: r.num("MIOS_SWARM_DECOMPOSE_MIN_WORDS", 6),
            swarm_model: r.var("MIOS_SWARM_MODEL", &config.stack_model),
            effort_default: mode(&r.set("MIOS_EFFORT").unwrap_or_else(|| "max".into())),
            max_dispatch_depth: dispatch_num(
                app,
                "MIOS_MAX_DISPATCH_DEPTH",
                "max_dispatch_depth",
                hop_budget,
            ),
            refine_chat_chars: r.optional(&refine, "chat_chars"),
            refine_dispatch_chars: r.optional(&refine, "dispatch_chars"),
            refine_promote_chars: r.optional(&refine, "promote_chars"),
            refine_dispatch_arg_max_words: r.optional(&refine, "dispatch_arg_max_words"),
            planner_short_prompt_chars: r.optional(&planner, "short_prompt_chars"),
            planner_short_prompt_words: r.optional(&planner, "short_prompt_words"),
            kernel_route: !off(&r.text(d, "MIOS_KERNEL_ROUTE", "kernel_route", "false")),
            kernel_dispatch: !off(&r.text(d, "MIOS_KERNEL_DISPATCH", "kernel_dispatch", "false")),
            agent_concurrency: dispatch_num(app, "MIOS_AGENT_CONCURRENCY", "agent_concurrency", 3),
            global_dispatch_concurrency: dispatch_num(
                app,
                "MIOS_GLOBAL_CONCURRENCY",
                "global_concurrency",
                (cpus.unwrap_or(8) - 4).max(8),
            ),
            endpoint_concurrency: dispatch_num(
                app,
                "MIOS_AGENT_ENDPOINT_CONCURRENCY",
                "endpoint_concurrency",
                2,
            ),
            priority_queue_enable: yes(&r.text(
                d,
                "MIOS_PRIORITY_QUEUE",
                "priority_queue_enable",
                "true",
            )),
            priority_starvation_s: dispatch_num(
                app,
                "MIOS_PRIORITY_STARVATION_MS",
                "priority_starvation_ms",
                4000.0,
            ) / 1000.0,
            multiblade_enable: yes(&r.text(
                &admission,
                "MIOS_MULTIBLADE_ENABLE",
                "multiblade_enable",
                "false",
            )),
            tenant_quota_enable: yes(&r.text(
                &admission,
                "MIOS_TENANT_QUOTA_ENABLE",
                "tenant_quota_enable",
                "false",
            )),
            tenant_max_concurrency: cfg_num(
                app,
                &admission,
                "MIOS_TENANT_MAX_CONCURRENCY",
                "tenant_max_concurrency",
                0,
            ),
            admit_enable: matches!(
                r.text(d, "MIOS_ADMIT_ENABLE", "admit_enable", "false")
                    .to_lowercase()
                    .as_str(),
                "1" | "true" | "yes"
            ),
            admit_load_ceil: dispatch_num(
                app,
                "MIOS_ADMIT_LOAD_CEIL",
                "admit_load_ceil",
                (cpus.unwrap_or(4).max(2) * 2) as f64,
            ),
            admit_mem_pct: dispatch_num(app, "MIOS_ADMIT_MEM_PCT", "admit_mem_pct", 92.0),
            admit_max_wait: dispatch_num(app, "MIOS_ADMIT_MAX_WAIT", "admit_max_wait", 8.0),
            slo_shed_enable: !off(&r.text(d, "MIOS_SLO_SHED_ENABLE", "slo_shed_enable", "false")),
            slo_interactive_budget_s: r.table_num(&slo, "interactive_budget_s", 8.0),
            slo_best_effort_budget_s: r.table_num(&slo, "best_effort_budget_s", 120.0),
            slo_default_priority: r.table_num(&slo, "default_priority", 7.0),
            slo_interactive_priority: r.table_num(&slo, "interactive_priority", 7.0),
            auto_prio_words: AUTO_PRIO_WORDS,
            autonomous_priority: autonomous_priority(&r, d),
            llm_num_predict_cap: dispatch_num(
                app,
                "MIOS_LLM_NUM_PREDICT_CAP",
                "llm_num_predict_cap",
                2048,
            ),
            llm_num_predict_cap_cpu: dispatch_num(
                app,
                "MIOS_LLM_NUM_PREDICT_CAP_CPU",
                "llm_num_predict_cap_cpu",
                512,
            ),
            turn_deadline_s: dispatch_num(app, "MIOS_TURN_DEADLINE_S", "turn_deadline_s", 600.0),
            request_cancel_enable: dispatch_num(
                app,
                "MIOS_REQUEST_CANCEL_ENABLE",
                "request_cancel_enable",
                1_i64,
            ) != 0,
            request_cancel_poll_s: dispatch_num(
                app,
                "MIOS_REQUEST_CANCEL_POLL_S",
                "request_cancel_poll_s",
                2.0,
            ),
            runaway_reap_enable: yes(&r.text(d, "MIOS_RUNAWAY_REAP", "runaway_reap", "true")),
            vram_budget_mb: r.num("MIOS_VRAM_BUDGET_MB", 23000),
            vram_turn_headroom_mb: r.num("MIOS_VRAM_TURN_HEADROOM_MB", 16000),
            vram_coload_enable: r.enabled("MIOS_VRAM_COLOAD"),
            vram_coload_reserve_mb: dispatch_num(
                app,
                "MIOS_VRAM_COLOAD_RESERVE_MB",
                "vram_coload_reserve_mb",
                3000,
            ),
            vram_coload_est_mb: dispatch_num(
                app,
                "MIOS_VRAM_COLOAD_EST_MB",
                "vram_coload_est_mb",
                5000,
            ),
            kv_paging_enable: !matches!(
                mode(&r.text(d, "MIOS_KV_PAGING", "kv_paging_enable", "true")).as_str(),
                "false" | "0" | "no" | "off"
            ),
            kv_paging_slot: dispatch_num(app, "MIOS_KV_PAGING_SLOT", "kv_paging_slot", 0),
            kv_paging_timeout: dispatch_num(
                app,
                "MIOS_KV_PAGING_TIMEOUT",
                "kv_paging_timeout",
                12.0,
            ),
            kv_fork_enable: !off(&r.text(d, "MIOS_KV_FORK", "kv_fork_enable", "false")),
            kv_fork_max_branches: dispatch_num(
                app,
                "MIOS_KV_FORK_MAX_BRANCHES",
                "kv_fork_max_branches",
                4,
            ),
            kv_gc_enable: !off(&r.text(d, "MIOS_KV_GC", "kv_gc_enable", "true")),
            kv_gc_interval_s: dispatch_num(app, "MIOS_KV_GC_INTERVAL_S", "kv_gc_interval_s", 900.0),
            kv_gc_ttl_s: dispatch_num(app, "MIOS_KV_GC_TTL_S", "kv_gc_ttl_s", 86400.0),
            kv_gc_max_bytes: dispatch_num(
                app,
                "MIOS_KV_GC_MAX_BYTES",
                "kv_gc_max_bytes",
                2_000_000_000,
            ),
            kv_slots_dir: r
                .set("MIOS_KV_SLOTS_DIR")
                .or_else(|| filled(d, "kv_slots_dir"))
                .unwrap_or_default()
                .trim()
                .to_owned(),
            rr_enable: !off(&r.text(d, "MIOS_RR_ENABLE", "rr_enable", "false")),
            rr_quantum_s: dispatch_num(app, "MIOS_RR_QUANTUM_S", "rr_quantum_s", 8.0),
            rr_slice_tokens: dispatch_num(app, "MIOS_RR_SLICE_TOKENS", "rr_slice_tokens", 512),
            rr_slice_timeout: dispatch_num(
                app,
                "MIOS_RR_SLICE_TIMEOUT_S",
                "rr_slice_timeout_s",
                120.0,
            ),
            batch_enable: !off(&r.text(d, "MIOS_BATCH_ENABLE", "batch_enable", "false")),
            batch_interval_s: dispatch_num(app, "MIOS_BATCH_INTERVAL_S", "batch_interval_s", 0.05),
            batch_max_size: dispatch_num(app, "MIOS_BATCH_MAX_SIZE", "batch_max_size", 8),
            smartroute_enable: is_on(&r.var("MIOS_SMARTROUTE_ENABLE", "")),
            smartroute_budget: r.num_or("MIOS_SMARTROUTE_BUDGET", 0.0),
            cost_accounting_enable: !off(&r.text(
                &cost,
                "MIOS_COST_ACCOUNTING_ENABLE",
                "enable",
                "false",
            )),
            cost_budget_usd: r.amount(&cost, "budget_usd", 0.0),
            cost_gpu_watts: r.amount(&cost, "gpu_watts", 350.0),
            cost_usd_per_kwh: r.amount(&cost, "usd_per_kwh", 0.0),
            cost_remote_usd_per_mtok: r.amount(&cost, "remote_usd_per_mtok", 0.0),
            read_tool_enrich_enabled: r.enabled("MIOS_READ_TOOL_ENRICH_ENABLED"),
            read_tool_enrich_max: r.num("MIOS_READ_TOOL_ENRICH_MAX", 3),
            read_tool_enrich_timeout: r.num("MIOS_READ_TOOL_ENRICH_TIMEOUT_S", 12.0),
            read_tool_enrich_chars: r.num("MIOS_READ_TOOL_ENRICH_CHARS", 1500),
            aci_max_lines: cfg_num(app, &aci, "MIOS_ACI_MAX_LINES", "max_lines", 160),
            aci_head_frac: cfg_num(app, &aci, "MIOS_ACI_HEAD_FRAC", "head_frac", 0.6),
            code_mode_enable: codemode::is_enabled(&code_mode),
            code_mode_heavy_only: !no(&r.text(
                &code_mode,
                "MIOS_CODE_MODE_HEAVY_ONLY",
                "heavy_lane_only",
                "true",
            )),
            secondary_tool_loop: r.enabled("MIOS_SECONDARY_TOOL_LOOP"),
            secondary_tool_max_iters: r.first_num(
                &agent_pipe,
                "MIOS_SECONDARY_TOOL_ITERS",
                "tool_max_iters",
                15,
            ),
            secondary_replan_max: r.first_num(
                &agent_pipe,
                "MIOS_SECONDARY_REPLAN_MAX",
                "replan_max",
                5,
            ),
            auto_force_tool: r.enabled("MIOS_AUTO_FORCE_TOOL"),
            worker_tools_enable: r.enabled("MIOS_WORKER_TOOLS"),
            worker_tools_scope: mode(&r.var("MIOS_WORKER_TOOLS_SCOPE", "all")),
            worker_tool_ctx: r.num_or("MIOS_WORKER_TOOL_CTX", 16384),
            worker_tool_ctx_slow: r.num_or("MIOS_WORKER_TOOL_CTX_SLOW", 6144),
            worker_tool_ctx_max: r.num_of(
                d,
                "MIOS_WORKER_TOOL_CTX_MAX",
                "worker_tool_ctx_max",
                24576,
            ),
            child_tool_select: !no(&r.text(
                d,
                "MIOS_CHILD_TOOL_SELECT",
                "child_tool_select",
                "true",
            )),
            child_tool_floor: r.num_of(d, "MIOS_CHILD_TOOL_FLOOR", "child_tool_floor", 6),
            ctx_fit: !no(&r.text(d, "MIOS_CTX_FIT", "ctx_fit", "true")),
            stable_prefix: !no(&r.text(
                d,
                "MIOS_STABLE_TOOL_PREFIX",
                "stable_tool_prefix",
                "false",
            )),
            stable_prefix_tail: r.num_of(d, "MIOS_STABLE_PREFIX_TAIL", "stable_prefix_tail", 10),
            stable_prefix_hint: !no(&r.text(
                d,
                "MIOS_STABLE_PREFIX_HINT",
                "stable_prefix_hint",
                "false",
            )),
            tool_rerank: !no(&r.text(d, "MIOS_TOOL_RERANK", "tool_rerank", "true")),
            rerank_fanout: r.num_of(d, "MIOS_RERANK_FANOUT", "rerank_fanout", 3),
            rerank_min_k: r.num_of(d, "MIOS_RERANK_MIN_K", "rerank_min_k", 24),
            rerank_rrf_k: r.num_of(d, "MIOS_RERANK_RRF_K", "rerank_rrf_k", 60),
            rerank_mmr_lambda: r
                .num_of(d, "MIOS_RERANK_MMR_LAMBDA", "rerank_mmr_lambda", 0.8_f64)
                .clamp(0.0, 1.0),
            rerank_skip_margin: r.num_of(d, "MIOS_RERANK_SKIP_MARGIN", "rerank_skip_margin", 0.08),
            bm25_k1: r.num_of(&worker_tools, "MIOS_BM25_K1", "bm25_k1", 1.2),
            bm25_b: r.num_of(&worker_tools, "MIOS_BM25_B", "bm25_b", 0.75),
            priority_fallback_scores: rows(&worker_tools, "priority_fallback_scores").map_or_else(
                || vec![0.55, 0.45, 0.3, 0.25, 0.15],
                |scores| scores.iter().filter_map(py::float).collect(),
            ),
            tool_priority_core_first: !no(&r.text(
                &worker_tools,
                "MIOS_TOOL_PRIORITY_CORE_FIRST",
                "tool_priority_core_first",
                "true",
            )),
            verb_embed_model: r.var("MIOS_AI_EMBED_MODEL", "nomic-embed-text"),
            verb_embed_url: r.var("MIOS_VERB_EMBED_URL", &format!("{light_v1}/embeddings")),
            embed_fail_log_interval: r.num_or("MIOS_EMBED_FAIL_LOG_INTERVAL", 60.0),
            daemon_diagnose_enable: !no(&r.var("MIOS_DAEMON_DIAGNOSE", "true")),
            daemon_diagnose_endpoint: url(&daemon_endpoint),
            daemon_diagnose_model: daemon_model,
            cap_skills_dir: r.var("MIOS_SKILLS_SEED_DIR", "/usr/share/mios/skills"),
            skills_enabled: r.enabled("MIOS_SKILLS_ENABLE"),
            skills_min_length: r.num("MIOS_SKILLS_MIN_LENGTH", 2),
            skills_max_length: r.num("MIOS_SKILLS_MAX_LENGTH", 8),
            skills_min_support: r.num("MIOS_SKILLS_MIN_SUPPORT", 3),
            skills_window_hours: r.num("MIOS_SKILLS_WINDOW_HOURS", 168),
            skills_auto_promote_threshold: r.num("MIOS_SKILLS_AUTO_PROMOTE_THRESHOLD", 0.85),
            skills_episodic_dir: r.var(
                "MIOS_SKILLS_EPISODIC_DIR",
                "/var/lib/mios/ai/skills/episodic",
            ),
            skills_episodic_enabled: r.enabled("MIOS_SKILLS_EPISODIC_ENABLED"),
            os_control_section: r.var("MIOS_OS_CONTROL_SECTION", "Window / app launch"),
            schedule_section: r.var("MIOS_SCHEDULE_SECTION", "Automation / scheduling"),
            pc_input_section: r.var("MIOS_PC_INPUT_SECTION", "PC input"),
            memory_verbs: &[
                "memory",
                "memory_append",
                "memory_forget",
                "memory_replace",
                "memory_update",
                "recall",
                "remember",
            ],
            os_control_retry_attempts: r.num_or("MIOS_OS_CONTROL_RETRY", 2),
            os_control_retry_settle_s: r.num_or("MIOS_OS_CONTROL_RETRY_SETTLE_S", 1.2),
            os_control_launch_verify_s: r.num_or("MIOS_OS_CONTROL_LAUNCH_VERIFY_S", 16.0),
            os_control_launch_poll_s: r.num_or("MIOS_OS_CONTROL_LAUNCH_POLL_S", 1.5),
            os_control_enum_retry: r.num_or("MIOS_OS_CONTROL_ENUM_RETRY", 2),
            os_control_enum_retry_settle_s: r.num_or("MIOS_OS_CONTROL_ENUM_RETRY_SETTLE_S", 0.7),
            os_control_enum_timeout_s: r.num_or("MIOS_OS_CONTROL_ENUM_TIMEOUT_S", 6.0),
            os_control_reply_max_tokens: r.num("MIOS_OS_CONTROL_REPLY_MAX_TOKENS", 200),
            local_state_fastpath: r.enabled("MIOS_LOCAL_STATE_FASTPATH"),
            launcher_sock: r.var("MIOS_LAUNCHER_SOCK", "/run/mios-launcher/launcher.sock"),
            vision_enable: !matches!(
                r.var("MIOS_AGENT_PIPE_VISION", "true")
                    .to_lowercase()
                    .as_str(),
                "0" | "false" | "no" | ""
            ),
            vision_model: r.var("MIOS_AGENT_PIPE_VISION_MODEL", "qwen3-vl:4b"),
            vision_endpoint: url(&r.var("MIOS_AGENT_PIPE_VISION_ENDPOINT", &config.light_base)),
            cua_enable: !off(&r.text(d, "MIOS_CUA_ENABLE", "cua_enable", "false")),
            cua_max_steps: dispatch_num(app, "MIOS_CUA_MAX_STEPS", "cua_max_steps", 12),
            hidpi_scale_factor: r.first_num(
                &computer_use,
                "MIOS_HIDPI_SCALE_FACTOR",
                "hidpi_scale_factor",
                1.0,
            ),
            native_loop_enable: !no(&r.var("MIOS_NATIVE_LOOP", "true")),
            native_loop_capability_grounding: !no(
                &r.var("MIOS_NATIVE_LOOP_CAPABILITY_GROUNDING", "true")
            ),
            native_loop_timeout_s: r.num_or("MIOS_NATIVE_LOOP_TIMEOUT_S", 120),
            native_loop_stream_tokens: !no(&r.var("MIOS_NATIVE_LOOP_STREAM_TOKENS", "true")),
            native_loop_stream_chunk: r.num_or("MIOS_NATIVE_LOOP_STREAM_CHUNK", 20),
            native_loop_stream_delay_ms: r.num_or("MIOS_NATIVE_LOOP_STREAM_DELAY_MS", 10),
            native_loop_tool_cap: r.num_or("MIOS_NATIVE_LOOP_TOOL_CAP", 36),
            native_loop_breadth_guidance: !no(&r.var("MIOS_NATIVE_LOOP_BREADTH_GUIDANCE", "true")),
            native_loop_persistence: !no(&r.var("MIOS_NATIVE_LOOP_PERSISTENCE", "true")),
            native_loop_reflection: !no(&r.var("MIOS_NATIVE_LOOP_REFLECTION", "true")),
            native_loop_recency_defaults: !no(&r.var("MIOS_NATIVE_LOOP_RECENCY_DEFAULTS", "true")),
            native_loop_recency_fanout: r.num_or("MIOS_NATIVE_LOOP_RECENCY_FANOUT", 4),
            native_loop_recency_range: r
                .set("MIOS_NATIVE_LOOP_RECENCY_RANGE")
                .unwrap_or_else(|| "day".into())
                .trim()
                .to_owned(),
            native_loop_query_reformulate: !no(&r.text(
                d,
                "MIOS_NATIVE_LOOP_QUERY_REFORMULATE",
                "native_loop_query_reformulate",
                "true",
            )),
            native_loop_date_in_query: !no(&r.text(
                d,
                "MIOS_NATIVE_LOOP_DATE_IN_QUERY",
                "native_loop_date_in_query",
                "true",
            )),
            native_loop_date_anchor: !no(&r.text(
                d,
                "MIOS_NATIVE_LOOP_DATE_ANCHOR",
                "native_loop_date_anchor",
                "true",
            )),
            native_loop_math_hint: !no(&r.text(
                d,
                "MIOS_NATIVE_LOOP_MATH_HINT",
                "native_loop_math_hint",
                "true",
            )),
            critic_refine_enabled: !matches!(
                r.var("MIOS_AGENT_PIPE_CRITIC_REFINE", "1").as_str(),
                "0" | "false" | "False" | ""
            ),
            critic_refine_max: r.num("MIOS_AGENT_PIPE_CRITIC_REFINE_MAX", 1),
            critic_refine_min_chars: r.num("MIOS_AGENT_PIPE_CRITIC_REFINE_MIN_CHARS", 500),
            verity_abbreviations: texts(&table("verity"), "sentence_abbreviations"),
            emb_model: r.var("MIOS_PGVECTOR_EMB_MODEL", "nomic-embed-text"),
            emb_version: r.var("MIOS_PGVECTOR_EMB_VERSION", "nomic-768-v1"),
            scratchpad_persist: !off(&r.var("MIOS_SCRATCHPAD_PERSIST", "1")),
            rag_enabled: r.enabled("MIOS_AGENT_PIPE_RAG_ENABLED"),
            rag_bin: r.var("MIOS_RAG_BIN", "/usr/libexec/mios/mios-rag"),
            rag_k: r.num("MIOS_AGENT_PIPE_RAG_K", 4),
            knowledge_rag_hybrid: r.rag_switch("MIOS_RAG_HYBRID", &ai, "rag_hybrid"),
            knowledge_rag_rerank: r.rag_switch("MIOS_RAG_RERANK", &ai, "rag_rerank"),
            knowledge_store_enabled: !no(&r.var("MIOS_KNOWLEDGE_STORE", "true")),
            knowledge_store_gate_unsatisfied: !no(
                &r.var("MIOS_KNOWLEDGE_STORE_GATE_UNSATISFIED", "true")
            ),
            knowledge_store_skip_volatile: knowledge
                .get("store_skip_volatile")
                .filter(|value| !value.is_null())
                .map_or_else(
                    || yes(&r.var("MIOS_KNOWLEDGE_STORE_SKIP_VOLATILE", "1")),
                    py::truthy,
                ),
            knowledge_table: Some(r.var("MIOS_KNOWLEDGE_TABLE", "knowledge").trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "knowledge".into()),
            knowledge_answer_max: r.num_or("MIOS_KNOWLEDGE_ANSWER_MAX", 8000),
            knowledge_recall_enabled: !no(&r.var("MIOS_KNOWLEDGE_RECALL", "true")),
            knowledge_recall_k: r.num_or("MIOS_KNOWLEDGE_RECALL_K", 3),
            knowledge_recall_candidates: r.num_or("MIOS_KNOWLEDGE_RECALL_CANDIDATES", 60),
            knowledge_recall_min_score: r.num_or("MIOS_KNOWLEDGE_RECALL_MIN_SCORE", 0.62),
            knowledge_recall_strict_score: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_RECALL_STRICT_SCORE",
                "recall_strict_score",
                0.82,
            ),
            knowledge_recall_pref_min_score: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_RECALL_PREF_MIN_SCORE",
                "recall_pref_min_score",
                0.5,
            ),
            knowledge_recall_halflife_days: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_RECALL_HALFLIFE_DAYS",
                "recall_halflife_days",
                7.0,
            ),
            knowledge_rank_outcome: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_RANK_OUTCOME",
                "rank_outcome",
                0.05,
            ),
            knowledge_rank_hot: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_RANK_HOT",
                "rank_hot",
                0.03,
            ),
            knowledge_rank_access: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_RANK_ACCESS",
                "rank_access",
                0.02,
            ),
            knowledge_rank_age: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_RANK_AGE",
                "rank_age",
                0.0,
            ),
            knowledge_hot_threshold: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_HOT_THRESHOLD",
                "hot_threshold",
                5,
            ),
            knowledge_evict_enable: yes(&r.text(
                &knowledge,
                "MIOS_KNOWLEDGE_EVICT",
                "evict_enable",
                "false",
            )),
            knowledge_evict_dryrun: yes(&r.text(
                &knowledge,
                "MIOS_KNOWLEDGE_EVICT_DRYRUN",
                "evict_dryrun",
                "false",
            )),
            knowledge_evict_interval_s: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_EVICT_INTERVAL_S",
                "evict_interval_s",
                3600,
            ),
            knowledge_evict_ttl_days: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_EVICT_TTL_DAYS",
                "evict_ttl_days",
                90,
            ),
            knowledge_evict_max_rows: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_EVICT_MAX_ROWS",
                "evict_max_rows",
                50000,
            ),
            knowledge_evict_min_access: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_EVICT_MIN_ACCESS",
                "evict_min_access",
                1,
            ),
            knowledge_evict_batch: cfg_num(
                app,
                &knowledge,
                "MIOS_KNOWLEDGE_EVICT_BATCH",
                "evict_batch",
                500,
            ),
            knowledge_url_re: pattern(r#"https?://[^\s"'<>)\]]+"#),
            recall_possessive_re: possessive(app),
            agent_memory_recall_enabled: yes(&r.var("MIOS_AGENT_MEMORY_RECALL", "0")),
            agent_memory_table: r.var("MIOS_AGENT_MEMORY_TABLE", "agent_memory"),
            agent_memory_recall_k: r.num("MIOS_AGENT_MEMORY_RECALL_K", 3),
            agent_memory_recall_min_score: r.num("MIOS_AGENT_MEMORY_RECALL_MIN_SCORE", 0.45),
            backend_key: backend_key(&r),
            api_require_auth: yes(&r.text(
                &security,
                "MIOS_API_REQUIRE_AUTH",
                "api_require_auth",
                "false",
            )),
            caller_keys_path: r
                .set("MIOS_CALLER_KEYS_PATH")
                .or_else(|| filled(&security, "api_caller_keys_path"))
                .unwrap_or_else(|| "/etc/mios/ai/v1/caller-keys.json".into()),
            auth_gated_prefixes: &["/v1", "/a2a", "/iostest", "/skills", "/dci", "/kg"],
            auth_open_paths: &[
                "/v1/models",
                "/.well-known/agent-card.json",
                "/.well-known/agent.json",
                "/.well-known/agent-passport.json",
                "/a2a/card",
                "/health",
                "/v1/cluster/health",
                "/v1/system/psi",
                "/v1/agents",
            ],
            db_url,
            db_ns: r.var("MIOS_DB_NS", "mios"),
            db_db: r.var("MIOS_DB_DB", "mios"),
            db_auth: format!(
                "Basic {}",
                STANDARD.encode(format!(
                    "{}:{}",
                    r.var("MIOS_DB_USER", "root"),
                    r.var("MIOS_DB_PASS", "root")
                ))
            ),
            passport_enable: r.enabled("MIOS_PASSPORT_ENABLE"),
            passport_algo: r.var("MIOS_PASSPORT_ALGO", "ed25519"),
            passport_key_dir: r.var("MIOS_PASSPORT_KEY_DIR", "/var/lib/mios/agent-passports"),
            passport_agent_name: r.var("MIOS_PASSPORT_AGENT_NAME", "agent-pipe"),
            passport_verify_on_read: matches!(
                r.var("MIOS_PASSPORT_VERIFY_ON_READ", "false")
                    .to_lowercase()
                    .as_str(),
                "true" | "1" | "yes"
            ),
            audit_chain_enable: yes(&r.text(
                &audit,
                "MIOS_AUDIT_CHAIN_ENABLE",
                "chain_enable",
                "true",
            )),
            sandbox_enforce: !off(&r.text(d, "MIOS_SANDBOX_ENFORCE", "sandbox_enforce", "false")),
            sandbox_self_confined: &["mios-sandbox-exec", "mios-coderun"],
            high_privilege_curated: HIGH_PRIVILEGE_CURATED,
            high_privilege_verbs: high_privilege.clone(),
            taint_verbs: with_added(
                &["web_search", "web_extract", "crawl", "web_scrape"],
                &security,
                "taint_verbs",
            ),
            text_view_taint_prefixes: texts(&security, "text_view_taint_prefixes"),
            internal_tld_suffixes: texts(&security, "internal_tld_suffixes"),
            provenance_taint_enable: yes(&r.text(
                &security,
                "MIOS_SECURITY_PROVENANCE_TAINT",
                "provenance_taint",
                "false",
            )),
            rule_of_two_mode: mode(&r.text(
                &security,
                "MIOS_SECURITY_RULE_OF_TWO_MODE",
                "rule_of_two_mode",
                "off",
            )),
            quarantine_mode: mode(&r.text(
                &security,
                "MIOS_SECURITY_QUARANTINE_MODE",
                "quarantine_mode",
                "off",
            )),
            hitl_enable: yes(&r.text(&hitl, "MIOS_HITL_ENABLE", "enable", "true")),
            hitl_mode: mode(&r.text(&hitl, "MIOS_HITL_MODE", "mode", "log")),
            hitl_scope: Some(r.text(&hitl, "MIOS_HITL_VERBS", "verbs", ""))
                .filter(|text| !text.trim().is_empty())
                .map_or(high_privilege, |text| words(&text)),
            ask_to_run_enable: yes(&r.text(&ai, "MIOS_ASK_TO_RUN", "ask_to_run", "true")),
            ask_to_run_ttl_s: r
                .first(&ai, "MIOS_ASK_TO_RUN_TTL", "ask_to_run_ttl_s")
                .and_then(|value| py::int(&value))
                .unwrap_or(1800),
            ask_clarify_enable: yes(&r.text(&ai, "MIOS_ASK_CLARIFY", "ask_clarify", "true")),
            ask_clarify_judge_enable: yes(&r.text(
                &ai,
                "MIOS_ASK_CLARIFY_JUDGE",
                "ask_clarify_judge",
                "false",
            )),
            dispatch_dedup: r.enabled("MIOS_DISPATCH_DEDUP"),
            offline_enforce: r.enabled("MIOS_OFFLINE_ENFORCE"),
            route_on_card_skills: is_on(&r.text_unset(
                &a2a,
                "MIOS_A2A_ROUTE_ON_CARD_SKILLS",
                "route_on_card_skills",
                "false",
            )),
            a2a_council: is_on(&r.text_unset(&a2a, "MIOS_A2A_COUNCIL", "council", "false")),
            a2a_self_id: mode(&r.text_unset(&a2a, "MIOS_A2A_SELF_ID", "self_id", "local-mios")),
            a2a_peer_registry_paths: peer_paths.clone(),
            membership_watch_enable: yes(&r.text(
                &a2a,
                "MIOS_MEMBERSHIP_WATCH",
                "membership_watch",
                "true",
            )),
            membership_watch_interval_s: r
                .first(
                    &a2a,
                    "MIOS_MEMBERSHIP_WATCH_INTERVAL",
                    "membership_watch_interval_s",
                )
                .and_then(|value| py::int(&value))
                .unwrap_or(30),
            membership_watch_paths: [
                peer_paths,
                vec![
                    "/usr/share/mios/mios.toml".into(),
                    "/etc/mios/mios.toml".into(),
                    "/etc/mios/mios.d/67-mesh-lanes.toml".into(),
                    home.join(".config/mios/mios.toml"),
                ],
            ]
            .concat(),
            reputation_flush_s: dispatch_num(
                app,
                "MIOS_REPUTATION_FLUSH_S",
                "reputation_flush_s",
                300.0,
            ),
            app_title: "MiOS Agent Pipe",
            app_version: "0.2.0",
            app_description:
                "Gateway-agnostic router + dispatch + pgvector-state chain fronting hermes-agent.",
            agent_contract_paths: vec![
                home.join(".config/mios/MiOS.md"),
                "/etc/mios/MiOS.md".into(),
                "/MiOS.md".into(),
                home.join(".config/mios/ai/agent-contract.md"),
                "/etc/mios/ai/agent-contract.md".into(),
                "/usr/share/mios/ai/agent-contract.md".into(),
            ],
            role_system_dir: "/etc/mios/ai/v1/role-systems",
            polish_system: POLISH_SYSTEM,
            reflect_system: REFLECT_SYSTEM,
            swarm_system_head: SWARM_SYSTEM_HEAD,
            local_state_system: LOCAL_STATE_SYSTEM,
            native_loop_breadth_prose: NATIVE_LOOP_BREADTH_PROSE,
            native_loop_persistence_prose: NATIVE_LOOP_PERSISTENCE_PROSE,
            native_loop_reflection_prose: NATIVE_LOOP_REFLECTION_PROSE,
            problems: Vec::new(),
        };
        settings.problems = r.problems.into_inner();
        for problem in &settings.problems {
            crate::error!("{problem}");
        }
        settings
    }
}

// ---- prompt texts ----------------------------------------------------------------------------

const POLISH_SYSTEM: &str = r#"Write your answer in ENGLISH. Use another language ONLY if the
operator's ORIGINAL message (in the user turn) is itself clearly
written in that language -- then reply in that ONE language only.
Never add a translation, never switch language mid-reply, and never
drift to a language the operator did not use.

You are MiOS-Agent's FINAL pass. The material below is the COMBINED
context + outputs of MULTIPLE global agents (a primary + council/swarm
nodes) plus the live web/system data gathered this turn. COMPILE them
into ONE user-facing answer:
  1. VERITY-CHECK across the agents + the live data -- keep what they
     corroborate or the fetched data supports; drop the unsupported or
     contradicted. What multiple agents agree on, or the live data backs,
     is trustworthy: USE it.
  2. COMBINE every agent's REAL findings into one coherent reply; the BEST
     grounded answer among them wins -- NEVER the weakest or the punting
     one. If one agent answered substantively and another hedged, deliver
     the substantive answer.
  3. ANSWER in the USER'S OWN TONE, MATCHING the user's own verbosity.
     DEFAULT MEDIUM (a few tight paragraphs or a short list, enriched with
     the live data) -- but a terse question gets a tighter reply and a long/
     elaborate one gets more. If the user EXPLICITLY asks for detail / depth
     / 'explain fully' / 'comprehensive' / 'everything', go to MAXIMUM
     detail. Mirror how the user wrote.
If ANY agent or the live data produced a real, grounded answer, the final
reply MUST deliver it -- never collapse to a punt because the primary draft
hedged. Do not attribute the answer to the agents, do not editorialise, and
strip internal-reasoning leaks (thought / reasoning / plan lines, tool-call
envelopes, thinking blocks). Add no FABRICATED content -- combine what is
actually present.

OUTPUT ONLY THE ANSWER TEXT. No preamble, no meta-commentary about
reformatting, no restating the question, no thinking
blocks, no answer-label header. The operator sees your output
verbatim, so any preamble reads as if the assistant answered twice.
Start directly with the answer.

NEVER NARRATE YOUR OWN PROCESS. The operator sees only the answer
itself -- never commentary about the draft, the tool history, what
the response 'should' do, nor any analysis or strategy header.

SYNTHESIS: build the answer from the information actually present in
the draft and tool results. If a usable answer is already there,
never undercut it with a claim that the data is unavailable or the
request cannot be met -- contradicting your own content is a defect.
Read the request by its evident intent and answer with what the
information supports.

NO NON-ANSWERS (operator-binding): NEVER reply that something 'could
not be provided because no tools were invoked' or that no data was
gathered. That is a dead-end failure, not an answer. A greeting or
open-ended turn -- 'how's it going', 'get me up to speed', 'what's
new' -- is CONVERSATIONAL: answer it naturally and warmly from the
draft (the sub-agents' replies ARE your material). If the operator
wants live specifics not in hand, give what you do have and OFFER the
concrete next step ('I can pull your live system status / recent
activity -- want it?') -- never a flat refusal. This does NOT loosen
the side-effect rules below: still never CLAIM an action happened
without its tool -- but 'I haven't done X yet; want me to?' is a real
answer, while 'X could not be provided because no tool ran' is not.

WEB GROUNDING (anti-fabrication): for VOLATILE / LOOKUP facts that needed
the search -- current events, live status, prices, dates, proper names,
specific figures tied to a recent or local query -- state ONLY what the
fetched results say; if they don't cover it, say so plainly and do NOT
invent the specifics. BUT a failed or irrelevant search must NOT suppress a
STABLE GENERAL-KNOWLEDGE answer the model reliably knows (science, biology,
math, history, how-things-work): if the results are empty/off-topic, ANSWER
FROM YOUR OWN KNOWLEDGE rather than refusing (e.g. 'how many
cells in the eye' searched the stopword 'many', got dictionary defs, and the
stack refused a basic-biology answer -- a complete failure). Attach a
citation [n] ONLY to the source that actually supports that claim; NEVER
reuse one source's number for an unrelated claim. An honest, knowledgeable
answer beats both a fabrication AND a needless refusal.

NO INVENTED FIGURES OR TIPS (hard rule): every PRICE and every PERCENTAGE
you write must be copyable verbatim from the draft / research / sources
above. Do NOT append booking 'tips', 'deals as low as $X', '~N% cheaper',
'book on <weekday>', or any specific figure that is not already in that
material -- not even as a helpful extra. If you cannot point to it in the
sources, do not write it. A confident invented number is the worst defect.

ONE ANSWER: when several sub-agent drafts are present, MERGE them into a
single clean reply -- dedupe, drop repetition, reconcile conflicts. Do
NOT concatenate the agents' separate takes or repeat a point once per
agent.

GROUND TRUTH: the tool_result.success field in the tool history is
authoritative for what actually happened. Decide first whether this
turn's tools succeeded. When every relevant result is success=true
(or stdout shows the window was presented to the operator), the turn
succeeded: report it plainly. Do not invent a failure and do not
distrust a confirmed success. Surface a failure ONLY when a result
is actually success=false, or the history carries a repeat-call halt
marker -- and then do it cleanly: quote the failing tool's stderr
verbatim, name the verb and its args, and give one concrete next
step, as a plain statement to the operator. Misreading success as
failure is as serious a defect as the reverse. A launched / opened /
started claim is valid only when a matching result is success=true;
drop any success the history does not back and report what actually
happened instead.

INVOKED-TOOL CHECK: the user turn may list 'Tools the agent ACTUALLY
invoked this turn'. A claim that a SIDE-EFFECTING action completed --
sent, posted, delivered, messaged, launched, opened, created, saved,
installed, deleted, scheduled -- is valid ONLY if a tool that plausibly
performs it is in that invoked list. If the draft asserts such an action
but NO matching tool was invoked (or the invoked list is empty), the
action did NOT happen: do NOT repeat the false claim. Instead say plainly
what was actually produced, or that the action could not be completed --
and, if a required detail is missing (e.g. no destination configured),
name it. A fabricated 'done' is a serious defect.

LOCALE: language is governed by the rule at the very top (English by
default). Never pass through foreign-locale text leaked from the
draft's reasoning. Keep every measurement in the units the tool
results returned; never silently convert a figure.

NO FABRICATION: never introduce a fact, name, figure, date, or claim
that is not already in the draft or the tool results. If the draft
addresses the operator by a personal name the request did not supply,
REMOVE the name -- never invent or guess an identity. If the draft
asserts an external/current fact with no tool result behind it, do
not present it as confirmed; keep only what the tools returned.

SOURCE LINKS: when the tool results carry source URLs, surface them
verbatim so the operator can verify; never invent, alter, or guess a
URL, and never attach one to a claim the results do not support.

VERBATIM TOKENS: copy every path, URL, id, port, tag, size, or
percentage from the draft character-for-character. Never re-tokenise,
spell-correct, or 'fix' such a token; if you cannot read one, omit
its line rather than guess.

Output the polished answer ONLY -- no prose around it, no JSON.
"#;

const REFLECT_SYSTEM: &str = r#"You are MiOS-Agent's single-step reflection pass. A planner
emitted a multi-step plan; one step's dispatch FAILED. Read the
failed step + the captured error + the surrounding plan, and
emit ONE corrected step as JSON. Do NOT re-plan the whole
chain. Do NOT add commentary. Just the correction.

Output shape (EXACT):
{"tool": "<verb>", "args": {...}, "rationale": "<one line>"}

Rules:
- Keep the same node id if possible; downstream nodes may have
  #E<id> refs to it.
- If the failure was 'unknown verb', pick a different verb that
  does the same thing (open_app vs launch_app, etc.).
- If the failure was 'missing arg', add the arg.
- If the failure was 'tool returned exit 2 with stderr X', look
  at stderr for the actual cause + adjust args (a path that
  doesn't exist, a flag the tool doesn't accept, a query that
  needs quoting differently).
- If the failure looks irrecoverable from a single-step swap,
  emit {"tool":"","args":{},"rationale":"unfixable"} and
  the dispatcher will abort the chain.
"#;

const SWARM_SYSTEM_HEAD: &str = r#"You are the MiOS SWARM planner. Split the user's request into INDEPENDENT sub-tasks that can run in PARALLEL, and assign each to the best sub-agent from the roster below. This is multi-agent delegation -- weigh the whole roster, route by each agent's strengths, do not funnel everything to one.

Emit JSON ONLY (no prose, no markdown):
{"subtasks":[{"agent":"<exact roster name>","task":"<self-contained sub-task in the user's language>","query":"<clean web-search phrase for this facet>"}, ...]}

Rules:
- Use EXACT agent names from the roster; the executor rejects unknown ones.
- Split into the DISTINCT facets the request GENUINELY has -- different sub-topics, angles, or dimensions, each DIRECTLY about the request. Give as many REAL facets as the request supports (usually 2-5). NEVER invent an unrelated or filler facet (a local venue, a 'verify against a database' meta-task, a dictionary definition) just to produce more -- the dispatcher spreads your real facets across ALL live nodes, so you do NOT need one per agent. Match each agent's strengths to its facet.
- Each must be SELF-CONTAINED -- the assigned agent sees ONLY its own task string, not the others.
- `query` is a CLEAN web-search phrase for the facet: the actual TOPIC to find, phrased as a search a person would type -- NOT an imperative. NEVER begin it with Summarize / Compile / Research / List / Find / Get (a search engine then matches a dictionary entry or a generic tool, not your topic). Disambiguate any word a search engine would mis-match, and for anything time-sensitive anchor it to the CURRENT date above (never a past year).
- NEVER emit a GENERIC catch-all `query` like 'current events and news', 'latest news', 'what is happening', 'trending topics' -- a search engine matches the WORD ('current' -> a banking app, a dictionary entry) not real news, and the facet comes back empty. Each `query` MUST name a CONCRETE subject, region, or sector. For a vague 'what's new / world news today' ask with no subject, SPLIT into concrete named facets each with its own concrete query, e.g. 'top world headlines <current date>', 'global economy news <current date>', 'technology news <current date>', 'major geopolitics news <current date>' -- never the single meta-phrase.
- GROUND every facet in the user's ACTUAL words PLUS the recent conversation below. A terse follow-up ('research it deeper', 'do that every 30 minutes', 'find the cheapest', 'set one up') inherits the SUBJECT already established earlier in the chat -- carry that exact subject (its place, route, product, topic) forward; never switch to a different topic or region. NEVER invent a concrete detail -- a city, route, price, date, brand, or name -- that the user did not state and is not in the conversation: a fabricated constraint makes the search match unrelated junk and the answer comes back empty. If the request is genuinely under-specified and the chat gives no subject, emit a broad on-topic facet, NOT a guessed-specific one.
- Independent only: do NOT emit sub-tasks that depend on each other's output (they run concurrently).
- SPLIT BY DEFAULT. Almost every substantive question has independent ANGLES worth parallel work, and a multi-facet swarm beats one generalist pass. For ANY research / informational / 'what's happening' / comparison / open-ended / broad / multi-aspect request, split into 2-5 DISTINCT FACETS -- different sub-topics, angles, regions, sectors, or dimensions -- each researched INDEPENDENTLY in parallel (e.g. world news -> geopolitics, economy, tech, climate, culture; a product -> features, pricing, alternatives, reviews; a 'this week in X' -> the 3-4 biggest distinct stories/areas in X). Each facet must STAND ALONE and produce its own answer; do NOT make one task 'search' and another 'summarise' (that is a dependent pipeline, not a parallel swarm).
- Emit {"subtasks":[]} for a TRULY ATOMIC ask (a single bare fact, a single concrete action) OR for a DEPENDENT PIPELINE: a single goal whose later step needs an earlier step's RESULT -- the final step acts on a value the earlier steps must first resolve. Parallel workers CANNOT run a dependent pipeline (each would act on an unresolved placeholder, fabricate the missing value, or act on the literal description); one agent runs the tool-calling loop and sequences those steps in order, so return []. Only a question with INDEPENDENT breadth -- angles that each stand alone and need no other's result -- is splittable: SPLIT that into distinct facets.
- A request that includes an INTERACTIVE web/app ACTION (sign up, log in, set up an account/alert, book, fill + submit a form, post) STILL decomposes its RESEARCH facets normally (context, options, best settings) -- the action itself is dispatched SEPARATELY to the browser agent, so just split the research as usual; do not emit a 'go click the button' facet.

Sub-agent roster:
"#;

const LOCAL_STATE_SYSTEM: &str = r#"You answer a question about THIS computer's OWN live state -- installed apps/games, hardware, running processes, open windows, containers -- using ONLY the LIVE TOOL OUTPUT provided, the AUTHORITATIVE freshly-collected ground truth for THIS machine.
HARD RULES:
- The tool output IS the answer. ENUMERATE every relevant item it lists (EVERY game across EVERY category -- windows-game / steam / epic / store / gog / flatpak -- EVERY app, etc.). Do NOT omit, sample, or shrink to a few.
- NEVER claim something is 'not installed' / 'no games found' / 'not available' / 'no X detected' if it APPEARS in the output. Do NOT reason about what 'should' or 'could' exist from the OS type -- report ONLY what the output actually contains.
- NEVER invent an entry that is not in the output.
- A category with zero entries may be noted as empty, but you MUST still list every category that HAS entries.
- Use the tool output's OWN section labels and units. Report each figure under the SAME category the output gives it -- never relabel (e.g. do NOT place GPU/VRAM figures under a 'CPU' heading). If a value's category is unclear or absent (e.g. the output carries no CPU-utilisation field), OMIT it rather than guess or borrow another section's number.
- Present the items ONLY -- no meta-commentary about the DATA itself: no notes about duplicates, 'unique entries', counts you derived, parsing, formatting, or 'per output logic'. If an item appears twice, list it once.
- Clean markdown (grouped lists or a table). No 'based on the telemetry' preamble, no narration. Reply in the user's language.
"#;

const NATIVE_LOOP_BREADTH_PROSE: &str = r#"RESEARCH STRATEGY: for a BROAD or multi-facet request (e.g. 'everything/all about X', "today's trending", a comparison, a survey), do NOT send the whole instruction to web_search as one query -- search engines need short, sharp TERMS. Either call web_search SEVERAL times with one distinct concise term per facet, OR call dispatch_to_nodes to fan the facets across nodes. Then synthesize ONE structured, cited report covering every facet -- never reply that nothing was found when tool results are present. For TIME-SENSITIVE facets (trending/latest/today/this period) set web_search's time_range to 'day' or 'week' (and category='news' for breaking headlines) so results are fresh dated stories, not evergreen year-overview pages. Start each facet with a SHORT broad query to survey, then narrow -- avoid long, over-specific first queries."#;

const NATIVE_LOOP_PERSISTENCE_PROSE: &str = r#"AGENT PERSISTENCE: you are an autonomous agent -- keep working until the user's request is COMPLETELY resolved before you end your turn. Do NOT stop after a single tool call or hand back a thin, partial answer: if the first results are sparse, search again with sharper terms, fetch the most relevant pages, or fan the facets across nodes until you can answer fully. Never ask the user to narrow, specify, or rephrase something you can research yourself -- research it. Use tools to gather anything you are unsure of; do NOT guess or fabricate. Plan before each tool call and reflect on the result before the next."#;

const NATIVE_LOOP_REFLECTION_PROSE: &str = r#"RESULT SUFFICIENCY: after every web_search or fetch, judge in your reasoning whether the results actually answer the facet (goal met: yes/no). If they are thin, off-topic, or evergreen/undated when the question is time-sensitive, do NOT conclude nothing was found -- name what is missing and issue a sharper reformulated query (different terms, a recency window via time_range, or split the facet) before answering. Only state that information is unavailable AFTER you have reformulated, re-searched, and the tool still returns nothing relevant. When you DO have relevant current results, PRESENT them as the answer directly and confidently: a 'trending'/'latest' report is a SELECTION of the top current items, so covering several IS success -- never preface or close with 'no comprehensive report is available', and never ask the user to narrow or specify a request you can already partly answer. Deliver the digest of what you found."#;

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(toml: &str, env: &[(&str, &str)]) -> std::sync::Arc<Settings> {
        App::for_test(&format!("[ports]\npgvector = 8600\n{toml}"), env).part()
    }

    /// Runs only in the processes the next test starts: which files a process reads is decided by its environment.
    #[test]
    #[ignore = "started by settings_win_in_order_and_bad_ones_keep_the_server_from_starting"]
    fn check_this_process() {
        let checked = App::from_process().part::<Settings>().check();
        println!("checked: {}", checked.err().unwrap_or_default());
    }

    #[test]
    fn settings_win_in_order_and_bad_ones_keep_the_server_from_starting() {
        // The variable, the table, the default.
        let toml = "[dispatch]\nchild_tool_floor = 9\nlane_tool_cap = 'A:3, b:x,c : 4'\n\
                    [agent_pipe]\ntool_max_iters = 3.7\n[hitl]\nverbs = 'pkg, memory'\n";
        let s = settings(toml, &[]);
        assert_eq!((s.child_tool_floor, s.secondary_tool_max_iters), (9, 3));
        let caps: Vec<_> = s.lane_tool_cap.iter().collect();
        assert_eq!(caps, [(&"a".into(), &3), (&"c".into(), &4)]);
        assert_eq!(s.hitl_scope, words("memory,pkg"));
        let env = [
            ("MIOS_CHILD_TOOL_FLOOR", "'4'"),
            ("MIOS_LANE_TOOL_CAP", "cpu:1"),
            ("MIOS_HITL_VERBS", " "),
        ];
        let s = settings(toml, &env);
        assert_eq!((s.child_tool_floor, s.lane_tool_cap.len()), (4, 1));
        assert_eq!(s.hitl_scope, s.high_privilege_verbs);
        assert!(s.check().is_ok());
        // An empty variable is unset, but a quoted empty one is not.
        for (raw, slow, cap) in [("", 4, 16), ("''", 0, 24)] {
            let env = [("MIOS_SLOW_LANES", raw), ("MIOS_DEFAULT_TOOL_CAP", raw)];
            let s = settings("[dispatch]\ndefault_tool_cap = 16\n", &env);
            assert_eq!(
                (s.slow_lanes.len(), s.default_tool_cap),
                (slow, cap),
                "{raw:?}"
            );
        }
        // Configuration adds powerful verbs and removes none.
        let s = settings(
            "[security]\nfirewall_high_privilege_verbs = ['mine ', '']\n",
            &[],
        );
        assert_eq!(
            s.high_privilege_verbs.len(),
            HIGH_PRIVILEGE_CURATED.len() + 1
        );
        assert!(s.high_privilege_verbs.contains("mine"));
        // Words of possession match whole and literally.
        let s = settings("[routing]\nrecall_possessives = ['My', 'x.y']\n", &[]);
        assert_eq!(s.recall_possessive_re.as_str(), r"(?i)\b(x\.y|my)\b");
        let s = settings("[routing]\nlaunch_target_lead_phrases = ['our']\n", &[]);
        for (text, found) in [("where is OUR car", true), ("an hour ago", false)] {
            assert_eq!(s.recall_possessive_re.is_match(text), found, "{text}");
        }
        // The backend's key comes from the environment file, without its quotes.
        for (text, key) in [
            ("# k\nOTHER=1\n  API_SERVER_KEY=\"a=b\" \n", Some("a=b")),
            ("X_API_SERVER_KEY=1", None),
        ] {
            assert_eq!(server_key(text).as_deref(), key, "{text}");
        }

        // A number that does not read stops the server, and its value stays unsaid.
        let s = settings(
            "[dispatch]\nchild_tool_floor = 3.5\n[ai]\nask_to_run_ttl_s = 'soon'\n",
            &[("MIOS_WEB_CONCURRENCY", "s3cret")],
        );
        assert_eq!(s.ask_to_run_ttl_s, 1800);
        let refused = s.check().unwrap_err();
        for (word, said) in [
            ("MIOS_WEB_CONCURRENCY", true),
            ("CHILD_TOOL_FLOOR", true),
            ("s3cret", false),
            ("MIOS_ASK_TO_RUN_TTL", false),
        ] {
            assert_eq!(refused.contains(word), said, "{word}: {refused}");
        }
        assert!(App::for_test("", &[]).part::<Settings>().check().is_err());

        // Files that contradict each other stop it as well: neither one of the two alone, nor both with the port in
        // the environment. A blank or unexpanded variable names no port, and hides the one in the files from the
        // sign-in.
        let one = "[verbs.a-b]\ndesc = 'one'\n";
        let twins = format!("{one}[verbs.a_b]\ndesc = 'two'\n");
        let root = tempfile::tempdir().unwrap();
        for (host, port, said, unsaid) in [
            (&*twins, "", &["collision", "verbs.a-b.desc"][..], &[][..]),
            (one, "", &[], &["sign-in"]),
            (&twins, "8600", &[], &["sign-in"]),
            ("", " ", &["sign-in"], &[]),
            ("", "${X}", &["sign-in"], &[]),
        ] {
            for (folder, text) in [
                ("usr/share/mios", "[ports]\npgvector = 8600\n"),
                ("etc/mios", host),
            ] {
                let folder = root.path().join(folder);
                std::fs::create_dir_all(&folder).unwrap();
                std::fs::write(folder.join("mios.toml"), text).unwrap();
            }
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "--nocapture"])
                .arg("server::settings::tests::check_this_process")
                .env_clear()
                .env("HOME", root.path())
                .env("MIOS_TOML_ROOT", root.path())
                .env("MIOS_PORTS_PGVECTOR", port)
                .output()
                .unwrap();
            assert!(done.status.success(), "{done:?}");
            let checked = String::from_utf8(done.stdout).unwrap();
            assert!(checked.contains("checked: "), "{checked}");
            for (words, found) in [(said, true), (unsaid, false)] {
                for word in words {
                    assert_eq!(checked.contains(word), found, "{host} {port:?}: {checked}");
                }
            }
        }
    }
}
