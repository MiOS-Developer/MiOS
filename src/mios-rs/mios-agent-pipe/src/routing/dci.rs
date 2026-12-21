// AI-hint: Deliberation over an agent's tool result: one critic pass, and rounds of four personas that end in a decision with its dissents.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dci.py, src/mios-rs/mios-agent-pipe/src/deliberate.rs, usr/share/mios/mios.toml
use crate::{
    app::{App, Part},
    kernel::config::{cfg_num, env_set, env_str, toml_section, Config},
    py,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// The `[dci]` settings and their `MIOS_AGENT_PIPE_DCI_*` variables (Python's `DCI_*` constants).
pub struct Dci {
    pub enabled: bool,
    pub model: String,
    pub endpoint: String,
    pub timeout_s: i64,
    pub max_tokens: i64,
    pub flow_enabled: bool,
    pub flow_r_max: i64,
    pub flow_timeout_s: i64,
    /// The confidence from which a critical act counts as dissent.
    pub flow_trigger_conf: f64,
    pub deliberate_enabled: bool,
    pub deliberate_r_max: i64,
    /// None uses the built-in patterns.
    pub consequential_patterns: Option<Vec<String>>,
}

impl Part for Dci {
    fn build(app: &App) -> Self {
        let config = app.part::<Config>();
        let table = toml_section(app, "dci");
        let not_off = |text: &str| !matches!(text, "false" | "0" | "no");
        let switch = |env: &str, key: &str, default: &str| {
            let text = env_set(app, env)
                .or_else(|| table.get(key).map(py::str))
                .unwrap_or_else(|| default.to_owned());
            not_off(&text.trim().to_lowercase())
        };
        let int = |env: &str, default: i64| cfg_num(app, &Value::Null, env, "", default);
        Dci {
            enabled: not_off(&env_str(app, "MIOS_AGENT_PIPE_DCI_ENABLED", "true").to_lowercase()),
            model: env_str(app, "MIOS_AGENT_PIPE_DCI_MODEL", &config.stack_model),
            endpoint: env_str(app, "MIOS_AGENT_PIPE_DCI_ENDPOINT", &config.light_base)
                .trim_end_matches('/')
                .to_owned(),
            timeout_s: int("MIOS_AGENT_PIPE_DCI_TIMEOUT_S", 20),
            max_tokens: int("MIOS_AGENT_PIPE_DCI_MAX_TOKENS", 400),
            flow_enabled: switch("MIOS_AGENT_PIPE_DCI_FLOW_ENABLED", "flow_enabled", "false"),
            flow_r_max: int("MIOS_AGENT_PIPE_DCI_FLOW_R_MAX", 3),
            flow_timeout_s: int("MIOS_AGENT_PIPE_DCI_FLOW_TIMEOUT_S", 20),
            flow_trigger_conf: cfg_num(
                app,
                &Value::Null,
                "MIOS_AGENT_PIPE_DCI_FLOW_TRIGGER_CONF",
                "",
                0.7,
            ),
            deliberate_enabled: switch(
                "MIOS_AGENT_PIPE_DCI_DELIBERATE_ENABLED",
                "deliberate_enabled",
                "true",
            ),
            deliberate_r_max: table.get("deliberate_r_max").and_then(py::int).unwrap_or(2),
            consequential_patterns: table
                .get("consequential_patterns")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| row.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .filter(|rows| !rows.is_empty()),
        }
    }
}

/// One of the typed acts a persona or the critic may answer with.
pub struct DciAct {
    pub name: &'static str,
    pub family: &'static str,
    pub intent: &'static str,
}

const fn act(name: &'static str, family: &'static str, intent: &'static str) -> DciAct {
    DciAct {
        name,
        family,
        intent,
    }
}

pub const DCI_ACTS: [DciAct; 14] = [
    act("frame", "orienting", "establish the problem definition"),
    act("clarify", "orienting", "request or supply clarification"),
    act(
        "reframe",
        "orienting",
        "restate the problem with a shifted lens",
    ),
    act(
        "propose",
        "generative",
        "offer a candidate solution / hypothesis",
    ),
    act("extend", "generative", "build on an existing proposal"),
    act("spawn", "generative", "open a new line of inquiry"),
    act("ask", "critical", "request evidence / probe an assumption"),
    act(
        "challenge",
        "critical",
        "contest a claim with a counter-argument",
    ),
    act("bridge", "integrative", "connect two distinct ideas"),
    act(
        "synthesize",
        "integrative",
        "merge disparate views into a coherent whole",
    ),
    act("recall", "integrative", "surface prior context / decisions"),
    act(
        "ground",
        "epistemic",
        "anchor a claim to verifiable evidence",
    ),
    act(
        "update",
        "epistemic",
        "revise a prior belief in light of new info",
    ),
    act(
        "recommend",
        "decisional",
        "advance a specific action / decision",
    ),
];

/// `_DCI_ACTS` as JSON: `{name: {family, intent}}`.
pub fn dci_acts() -> Value {
    let row = |act: &DciAct| {
        (
            act.name.to_owned(),
            json!({"family": act.family, "intent": act.intent}),
        )
    };
    Value::Object(DCI_ACTS.iter().map(row).collect::<Map<_, _>>())
}

/// The act names, sorted.
pub fn dci_act_names() -> Vec<&'static str> {
    let mut names: Vec<_> = DCI_ACTS.iter().map(|act| act.name).collect();
    names.sort_unstable();
    names
}

/// The JSON schema of one act.
pub fn dci_act_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "act": {
                "type": "string",
                "enum": dci_act_names(),
                "description": format!("Which of the {} DCI epistemic acts you are emitting.", DCI_ACTS.len()),
            },
            "content": {
                "type": "string",
                "description": "Free-form payload, 1-3 sentences. Mirror the chat language.",
            },
            "confidence": {
                "type": "number",
                "minimum": 0.0,
                "maximum": 1.0,
                "description": "0.0 = highly uncertain; 1.0 = certain.",
            },
            "targets": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Optional list of prior act-ids this act addresses (Phase B.2 tension tracking).",
            },
        },
        "required": ["act", "content", "confidence"],
    })
}

/// The critic's system prompt, which the prompt registry records as `dci_critic`.
pub fn dci_critic_system() -> &'static str {
    todo!("port")
}

/// (name, system prompt) of each persona in speaking order: framer, explorer, challenger, integrator.
/// The prompt registry records each as `dci_<name>`.
pub fn dci_personas() -> &'static [(&'static str, String); 4] {
    todo!("port")
}

/// Rounds of the four personas until one recommends. `r_max` None uses the configured limit.
/// Gives `{decision, rounds, dissents, converged, rounds_used, workspace}`.
pub fn run_dci_flow<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    envelope: &'a Value,
    session_id: Option<&'a str>,
    r_max: Option<i64>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

/// Deliberate when the prompt is consequential, then criticise the result, and run the flow when the critic
/// dissents. Callers run it with `ctx::spawn`.
pub fn critic_then_maybe_flow<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    envelope: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// The critic's one act (`act`, `content`, `confidence`, `targets`), or None when it is off or gave no valid one.
pub fn dci_critic_pass<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    envelope: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move { todo!("port") })
}
