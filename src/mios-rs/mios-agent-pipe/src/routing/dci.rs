// AI-hint: Deliberation over an agent's tool result: one critic pass, and rounds of four personas that end in a decision with its dissents.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dci.py, src/mios-rs/mios-agent-pipe/src/deliberate.rs, usr/share/mios/mios.toml
use crate::{
    app::{App, Part},
    db,
    dbwrite::{db_create, db_fire_post, tool_call_sql, Create},
    deliberate::{consequential_patterns, is_consequential, packet_from_flow},
    http, info,
    kernel::config::{cfg_num, env_set, env_str, toml_section, Config},
    kernel::httpclient,
    py::{self, strip},
    routing::{
        jsonsalvage::loads_lenient,
        lanes_resolver::{inference_headers, pick_inference_backend},
    },
    warning,
};
use fancy_regex::Regex as Pattern;
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::sync::{Arc, LazyLock};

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
    pub consequential_patterns: Option<Vec<Pattern>>,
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
                .filter(|rows| !rows.is_empty())
                .map(|rows| consequential_patterns(rows.iter().filter_map(Value::as_str))),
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
    static TEXT: LazyLock<String> = LazyLock::new(|| {
        let mut acts: Vec<_> = DCI_ACTS.iter().collect();
        acts.sort_unstable_by_key(|act| act.name);
        let acts: Vec<_> = acts
            .iter()
            .map(|act| format!("  - {}: {} (family: {})", act.name, act.intent, act.family))
            .collect();
        format!(
            r#"You are a DCI Challenger agent (Deliberative Collective
Intelligence, arxiv 2603.11781). Examine the operator's prompt
and the agent's tool_result envelope. Emit ONE typed epistemic
act as structured JSON. No free-form prose.

Available acts (pick ONE):
{}

Output schema (JSON ONLY):
  {{"act":"<one of the 14>",
   "content":"<1-3 sentences in the chat language>",
   "confidence":<0.0-1.0>,
   "targets":[<optional act-ids you address>]}}

Heuristic for picking an act (Challenger persona):
- If the agent's result looks WRONG / unjustified -> challenge
  with a specific counter-argument.
- If a step seems UNJUSTIFIED -> ask for evidence.
- If the result is well-grounded -> ground (acknowledge +
  cite the evidence).
- If the result OBSOLETES a prior decision -> update.
- If unsure -> ask (low confidence is fine; emit it as a
  number).

Write any text in ENGLISH by default (another language only if the
user's own message is clearly in it). Output JSON ONLY -- no preamble,
no markdown."#,
            acts.join("\n")
        )
    });
    &TEXT
}

/// The acts each persona may answer with, sorted.
const FRAMER_ACTS: &[&str] = &["clarify", "frame", "reframe"];
const EXPLORER_ACTS: &[&str] = &["extend", "propose", "spawn"];
/// Also the acts that count as dissent.
const CHALLENGER_ACTS: &[&str] = &["ask", "challenge"];
const INTEGRATOR_ACTS: &[&str] = &[
    "bridge",
    "ground",
    "recall",
    "recommend",
    "synthesize",
    "update",
];

fn allowed_acts(persona: &str) -> &'static [&'static str] {
    match persona {
        "framer" => FRAMER_ACTS,
        "explorer" => EXPLORER_ACTS,
        "challenger" => CHALLENGER_ACTS,
        _ => INTEGRATOR_ACTS,
    }
}

fn find_act(name: &str) -> Option<&'static DciAct> {
    static ACTS: [DciAct; 14] = DCI_ACTS;
    ACTS.iter().find(|act| act.name == name)
}

fn persona_prompt(role: &str, job: &str, allowed: &[&str]) -> String {
    let acts: Vec<_> = allowed
        .iter()
        .filter_map(|name| find_act(name))
        .map(|act| format!("  - {}: {}", act.name, act.intent))
        .collect();
    format!(
        r#"You are the DCI {role} persona (arxiv 2603.11781).
Your job: {job}

You MUST emit EXACTLY ONE act from this list. Any other
act will be REJECTED and your contribution to this round
will be lost:
{}

Write the content in ENGLISH by default (another language only if
the operator's own message is clearly in it). Output JSON ONLY shaped:
  {{"act":"<name>","content":"<1-3 sentences>","confidence":<0-1>,"targets":[]}}
No preamble, no markdown, no commentary."#,
        acts.join("\n")
    )
}

/// (name, system prompt) of each persona in speaking order: framer, explorer, challenger, integrator.
/// The prompt registry records each as `dci_<name>`.
pub fn dci_personas() -> &'static [(&'static str, String); 4] {
    static PERSONAS: LazyLock<[(&'static str, String); 4]> = LazyLock::new(|| {
        [
            ("framer", "Framer", "establish the problem scope + clarify ambiguity. Read the operator's prompt + the envelope and decide what we're really deciding about."),
            ("explorer", "Explorer", "expand the option space. What alternative paths or framings has the Framer missed? What is the second-best option here?"),
            ("challenger", "Challenger", "interrogate the proposals + the envelope. What evidence is thin? What assumption looks shaky? Pick the most consequential weak point and contest it -- or ask for evidence if it's ambiguous."),
            ("integrator", "Integrator", "synthesize the Framer / Explorer / Challenger contributions into a coherent next step. When their views diverge, EXPLICITLY name the tension in your `content` -- do NOT paper over disagreement. On the final round emit `recommend` to close."),
        ]
        .map(|(name, role, job)| (name, persona_prompt(role, job, allowed_acts(name))))
    });
    &PERSONAS
}

const FINAL_ROUND: &str = "\n\nIMPORTANT: This is the FINAL round. You MUST emit `recommend` as your act -- not `synthesize`, not `bridge`. The workspace has reached R_max; the deliberation MUST close with a decision.";

static NULL: Value = Value::Null;

/// `(value or {}).get(key)`; a value that is neither empty nor an object is an error.
fn get<'v>(value: &'v Value, key: &str) -> Result<&'v Value, String> {
    match value {
        Value::Object(fields) => Ok(fields.get(key).unwrap_or(&NULL)),
        other if !py::truthy(other) => Ok(&NULL),
        _ => Err(format!("no object to read {key} from")),
    }
}

/// `(value or "")[:n]` of a text or a list; anything else is an error.
fn cut(value: &Value, n: usize) -> Result<Value, String> {
    match value {
        Value::String(text) => Ok(py::head(text, n).into()),
        Value::Array(rows) if !rows.is_empty() => Ok(rows.iter().take(n).cloned().collect()),
        other if !py::truthy(other) => Ok("".into()),
        _ => Err("neither text nor a list".into()),
    }
}

/// `value or []`
fn or_list(value: &Value) -> Value {
    if py::truthy(value) {
        value.clone()
    } else {
        json!([])
    }
}

/// A valid act: what the model wrote, with its confidence made a number from 0 to 1.
struct Said {
    act: &'static DciAct,
    confidence: f64,
    fields: Map<String, Value>,
}

impl Said {
    /// None unless the text holds one of the acts, and one that `allowed` admits.
    fn parse(who: &str, text: &str, allowed: Option<&[&str]>) -> Option<Said> {
        static FENCE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^\s*```(?:json)?\s*\n?|\n?```\s*$")
                .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
        });
        let Some(Value::Object(mut fields)) = loads_lenient(&FENCE.replace_all(text, "")) else {
            return None;
        };
        let act = find_act(fields.get("act")?.as_str()?)?;
        if allowed.is_some_and(|allowed| !allowed.contains(&act.name)) {
            info!("dci {who} emitted {} (not in family); rejecting", act.name);
            return None;
        }
        let confidence = match fields.get("confidence").map_or(Some(0.5), py::float) {
            None => 0.5,
            Some(given) if given <= 0.0 => 0.0,
            Some(given) if given < 1.0 => given,
            // Python's min(1.0, NaN) is 1.0.
            Some(_) => 1.0,
        };
        fields.insert("confidence".into(), confidence.into());
        Some(Said {
            act,
            confidence,
            fields,
        })
    }

    fn field(&self, key: &str) -> &Value {
        self.fields.get(key).unwrap_or(&NULL)
    }

    fn dissents(&self, dci: &Dci) -> bool {
        CHALLENGER_ACTS.contains(&self.act.name) && self.confidence >= dci.flow_trigger_conf
    }

    fn severity(&self, dci: &Dci) -> &'static str {
        if self.dissents(dci) {
            "warn"
        } else {
            "info"
        }
    }
}

/// One act from the deliberation model. None when it cannot be reached or its answer is no valid act; an error when
/// no lane could be chosen or the reply is not shaped as a chat completion.
async fn ask(
    app: &Arc<App>,
    who: &str,
    system: &str,
    user: String,
    timeout_s: i64,
    allowed: Option<&[&str]>,
) -> Result<Option<Said>, String> {
    let dci = app.part::<Dci>();
    let (endpoint, model) = pick_inference_backend(
        app,
        &dci.endpoint,
        &dci.model,
        &["MIOS_AGENT_PIPE_DCI_ENDPOINT"],
        &["MIOS_AGENT_PIPE_DCI_MODEL"],
        false,
    )
    .await?;
    let payload = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
        "response_format": {"type": "json_object"},
        "temperature": 0.0,
        "max_tokens": dci.max_tokens,
        "stream": false,
    });
    let request = http::Request::new("POST", format!("{endpoint}/chat/completions"))
        .headers(inference_headers(app, &endpoint))
        .body(payload.to_string())
        .timeout(timeout_s as f64);
    let Ok(reply) = httpclient::post(app, request).await else {
        return Ok(None);
    };
    if reply.status != 200 {
        return Ok(None);
    }
    let Ok(bytes) = reply.bytes().await else {
        return Ok(None);
    };
    let body: Value = match py::loads_bytes(&bytes) {
        Ok(body) => body,
        Err(e) => {
            warning!("dci {who} error: {e}");
            return Ok(None);
        }
    };
    let choices = get(&body, "choices")?;
    if !py::truthy(choices) {
        return Ok(None);
    }
    let first = choices.get(0).ok_or("choices is not a list")?;
    let content = get(get(first, "message")?, "content")?;
    if !py::truthy(content) {
        return Ok(None);
    }
    let content = content.as_str().ok_or("the content is not text")?;
    Ok(Said::parse(who, strip(content), allowed))
}

/// One persona's act on the workspace, with `persona` and `family` added.
async fn call_persona(
    app: &Arc<App>,
    persona: &str,
    system: &str,
    user_text: &str,
    workspace: &Value,
) -> Result<Option<Said>, String> {
    let summary = py::json(workspace).pretty(2, false, true);
    let user = format!(
        "OPERATOR PROMPT:\n{}\n\nCURRENT WORKSPACE STATE:\n{}\n\nYou are the {persona}. Emit ONE typed epistemic act now:",
        py::head(user_text, 1500),
        py::head(&summary, 3000),
    );
    let timeout_s = app.part::<Dci>().flow_timeout_s;
    let allowed = Some(allowed_acts(persona));
    let mut said = ask(app, persona, system, user, timeout_s, allowed).await?;
    if let Some(said) = &mut said {
        said.fields.insert("persona".into(), persona.into());
        said.fields.insert("family".into(), said.act.family.into());
    }
    Ok(said)
}

fn event_sql(app: &Arc<App>, row: &Value) -> String {
    let options = Create {
        now_fields: &["ts"],
        ..Create::default()
    };
    db_create(app, "event", row, options)
}

/// Rounds of the four personas until one recommends. `r_max` None uses the configured limit.
/// Gives `{decision, rounds, dissents, converged, rounds_used, workspace}`; an error when no lane could be chosen, or
/// the envelope or a reply is malformed. The events keep `session_id` as it was given.
pub fn run_dci_flow<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    envelope: &'a Value,
    session_id: &'a Value,
    r_max: Option<i64>,
) -> BoxFuture<'a, Result<Value, String>> {
    Box::pin(async move {
        let dci = app.part::<Dci>();
        let function = get(get(envelope, "tool_call")?, "function")?;
        let result = get(envelope, "tool_result")?;
        let mut workspace = json!({
            "user_prompt": py::head(user_text, 600),
            "envelope": {
                "tool": get(function, "name")?,
                "args": get(function, "arguments")?,
                "success": get(result, "success")?,
                "output": cut(get(result, "output")?, 500)?,
            },
            "frames": [],
            "proposals": [],
            "challenges": [],
            "syntheses": [],
        });
        let mut rounds: Vec<Value> = Vec::new();
        let mut decision = Value::Null;
        let mut dissents: Vec<Said> = Vec::new();
        for round in 1..=r_max.unwrap_or(dci.flow_r_max) {
            let mut acts = Vec::new();
            for (persona, system) in dci_personas() {
                let Some(said) = call_persona(app, persona, system, user_text, &workspace).await?
                else {
                    continue;
                };
                let fields = Value::Object(said.fields.clone());
                acts.push(fields.clone());
                let shelf = match said.act.family {
                    "orienting" => Some("frames"),
                    "generative" => Some("proposals"),
                    "critical" => Some("challenges"),
                    "integrative" | "epistemic" => Some("syntheses"),
                    _ => None,
                };
                match shelf.and_then(|shelf| workspace[shelf].as_array_mut()) {
                    Some(shelf) => shelf.push(fields),
                    None => decision = fields,
                }
                let row = json!({
                    "source": "mios-agent-pipe",
                    "kind": "dci_act",
                    "severity": said.severity(&dci),
                    "summary": format!("r{round}/{persona}/{} ({:.2})", said.act.name, said.confidence),
                    "act_type": said.act.name,
                    "payload": {
                        "round": round,
                        "persona": persona,
                        "act": said.act.name,
                        "family": said.act.family,
                        "confidence": said.confidence,
                        "content": cut(said.field("content"), 500)?,
                        "targets": or_list(said.field("targets")),
                        "session": session_id,
                    },
                });
                db_fire_post(app, event_sql(app, &row));
                if said.dissents(&dci) {
                    dissents.push(said);
                }
            }
            rounds.push(acts.into());
            if !decision.is_null() {
                break;
            }
        }
        if decision.is_null() {
            let (persona, system) = &dci_personas()[3];
            let system = format!("{system}{FINAL_ROUND}");
            let forced = call_persona(app, persona, &system, user_text, &workspace).await?;
            if let Some(said) = forced.filter(|said| said.act.name == "recommend") {
                decision = Value::Object(said.fields);
            }
        }
        let converged = !decision.is_null();
        for said in &dissents {
            let row = json!({
                "source": "mios-agent-pipe",
                "kind": "dissent",
                "severity": "warn",
                "summary": format!("unresolved {} ({:.2})", said.act.name, said.confidence),
                "act_type": said.act.name,
                "payload": {
                    "persona": said.field("persona"),
                    "content": cut(said.field("content"), 500)?,
                    "session": session_id,
                },
            });
            db::post(app, &event_sql(app, &row)).await;
        }
        let shelf = |name: &str| workspace[name].as_array().map_or(&[][..], Vec::as_slice);
        if let (false, Some(last)) = (converged, shelf("syntheses").last()) {
            decision = last.clone();
            decision["fallback"] = true.into();
        }
        Ok(json!({
            "decision": decision,
            "rounds": rounds,
            "dissents": dissents.into_iter().map(|said| said.fields).collect::<Vec<_>>(),
            "converged": converged,
            "rounds_used": rounds.len(),
            "workspace": {
                "frames": shelf("frames").len(),
                "proposals": shelf("proposals").len(),
                "challenges": shelf("challenges").len(),
                "syntheses": shelf("syntheses").len(),
            },
        }))
    })
}

/// Deliberate over a consequential prompt of a session and store the Decision Packet as a `fact_ledger` row.
async fn deliberate_consequential(
    app: &Arc<App>,
    user_text: &str,
    envelope: &Value,
    session_id: Option<&str>,
) -> Result<(), String> {
    let dci = app.part::<Dci>();
    let Some(session) = session_id.filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    if !dci.deliberate_enabled
        || !is_consequential(user_text, dci.consequential_patterns.as_deref())
    {
        return Ok(());
    }
    let rounds = Some(dci.deliberate_r_max);
    let result = run_dci_flow(app, user_text, envelope, &json!(session), rounds).await?;
    let packet = packet_from_flow(&result, session).to_dict();
    let row = json!({
        "session_id": session,
        "claim": py::json(&packet).dumps(true, true),
        "source": "dci_decision_packet",
    });
    let options = Create {
        now_fields: &["ts"],
        ..Create::default()
    };
    db::post(app, &db_create(app, "fact_ledger", &row, options)).await;
    Ok(())
}

/// Deliberate when the prompt is consequential, then criticise the result, and run the flow when the critic
/// dissents. Callers run it with `ctx::spawn`.
pub fn critic_then_maybe_flow<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    envelope: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if let Err(e) = deliberate_consequential(app, user_text, envelope, session_id).await {
            warning!("consequential deliberation failed: {e}");
        }
        let dci = app.part::<Dci>();
        if let Err(e) = critic_flow(app, &dci, user_text, envelope, session_id).await {
            warning!("dci critic failed: {e}");
        }
    })
}

/// The critic, then two rounds of the flow when it dissents; dissent left after them taints the session.
async fn critic_flow(
    app: &Arc<App>,
    dci: &Dci,
    user_text: &str,
    envelope: &Value,
    session_id: Option<&str>,
) -> Result<(), String> {
    let Some(said) = critic(app, dci, user_text, envelope, session_id).await? else {
        return Ok(());
    };
    if !dci.flow_enabled || !said.dissents(dci) {
        return Ok(());
    }
    let result = run_dci_flow(app, user_text, envelope, &json!(session_id), Some(2)).await?;
    let dissents = result["dissents"].as_array().map_or(0, Vec::len);
    let Some(session) = session_id.filter(|id| dissents > 0 && !id.is_empty()) else {
        return Ok(());
    };
    let row = json!({
        "tool": "dci_dissent",
        "args": {
            "dissent_count": dissents,
            "trigger_act": said.act.name,
            "trigger_conf": said.confidence,
        },
        "result_preview": format!("DCI flow surfaced {dissents} unresolved dissent(s) -- session tainted"),
        "success": false,
        "latency_ms": 0,
        "tainted": true,
        "taint_reason": format!("dci_dissent:{dissents}_unresolved_after_r{}", result["rounds_used"]),
    });
    db::post(app, &tool_call_sql(app, &row, session)).await;
    Ok(())
}

/// The critic's one act (`act`, `content`, `confidence`, `targets`), or None when it is off, failed or gave no valid
/// one.
pub fn dci_critic_pass<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    envelope: &'a Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        let dci = app.part::<Dci>();
        match critic(app, &dci, user_text, envelope, session_id).await {
            Ok(said) => said.map(|said| Value::Object(said.fields)),
            Err(e) => {
                warning!("dci critic failed: {e}");
                None
            }
        }
    })
}

async fn critic(
    app: &Arc<App>,
    dci: &Dci,
    user_text: &str,
    envelope: &Value,
    session_id: Option<&str>,
) -> Result<Option<Said>, String> {
    if !dci.enabled || user_text.is_empty() {
        return Ok(None);
    }
    let function = get(get(envelope, "tool_call")?, "function")?;
    let result = get(envelope, "tool_result")?;
    let compact = json!({
        "tool": get(function, "name")?,
        "args": get(function, "arguments")?,
        "success": get(result, "success")?,
        "output": cut(get(result, "output")?, 600)?,
        "stderr": cut(get(result, "stderr")?, 200)?,
        "exit_code": get(result, "exit_code")?,
    });
    let user = format!(
        "OPERATOR PROMPT:\n{}\n\nAGENT ENVELOPE:\n{}\n\nEmit ONE typed epistemic act now:",
        py::head(user_text, 1500),
        py::json(&compact).pretty(2, false, true),
    );
    let system = dci_critic_system();
    let Some(said) = ask(app, "critic", system, user, dci.timeout_s, None).await? else {
        return Ok(None);
    };
    let row = json!({
        "source": "mios-agent-pipe",
        "kind": "dci_act",
        "severity": said.severity(dci),
        "summary": format!("{}/{} ({:.2})", said.act.family, said.act.name, said.confidence),
        "act_type": said.act.name,
        "payload": {
            "act": said.act.name,
            "family": said.act.family,
            "confidence": said.confidence,
            "content": cut(said.field("content"), 600)?,
            "targets": or_list(said.field("targets")),
            "session": session_id,
        },
    });
    db_fire_post(app, event_sql(app, &row));
    Ok(Some(said))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::State, http::Uri, Router};
    use sha2::{Digest, Sha256};
    use std::{
        collections::{BTreeSet, HashMap},
        sync::Mutex,
        time::Duration,
    };

    fn sha(text: &str) -> String {
        let digest = Sha256::digest(text.as_bytes());
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The digests are of the Python service's own prompts.
    #[test]
    fn prompts_schema_and_settings_are_the_python_ones() {
        let mut prompts = vec![("critic", sha(dci_critic_system()))];
        prompts.extend(dci_personas().iter().map(|(name, text)| (*name, sha(text))));
        #[rustfmt::skip]
        let expected = [
            ("critic", "c3fee69b51527c7250f87257bf0ca29003a582d297370a73b1b42366e2b3e23a"),
            ("framer", "7973e8e2fc78091177a195042f5ef36dc6e8c5f5944ba12c3dd69824c1b334c9"),
            ("explorer", "f52ad11029462ab9d280ce82cadf23439f71e671eaa96d9a3429a558f5df8c05"),
            ("challenger", "4c58e9a006811b434835f96cf05df618cf1cd2532f928023168765fa264f6bb8"),
            ("integrator", "f0cb7fcde3749758b3d5921075b601a5c76ec751165a90ae59b709a90a3d1f34"),
        ];
        assert_eq!(
            prompts,
            expected.map(|(name, digest)| (name, digest.to_owned()))
        );
        assert_eq!(
            py::dumps(&dci_act_schema()),
            r#"{"type": "object", "properties": {"act": {"type": "string", "enum": ["ask", "bridge", "challenge", "clarify", "extend", "frame", "ground", "propose", "recall", "recommend", "reframe", "spawn", "synthesize", "update"], "description": "Which of the 14 DCI epistemic acts you are emitting."}, "content": {"type": "string", "description": "Free-form payload, 1-3 sentences. Mirror the chat language."}, "confidence": {"type": "number", "minimum": 0.0, "maximum": 1.0, "description": "0.0 = highly uncertain; 1.0 = certain."}, "targets": {"type": "array", "items": {"type": "string"}, "description": "Optional list of prior act-ids this act addresses (Phase B.2 tension tracking)."}}, "required": ["act", "content", "confidence"]}"#
        );
        let acts = dci_acts();
        let acts = acts.as_object().unwrap();
        let mut names: Vec<_> = acts.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!((names.len(), names), (14, dci_act_names()));
        let families: BTreeSet<_> = acts.values().map(|act| act["family"].as_str()).collect();
        assert_eq!(families.len(), 6);

        let toml = r#"
            [dci]
            flow_enabled = true
            deliberate_enabled = false
            deliberate_r_max = 4
            consequential_patterns = ["sail", "("]
        "#;
        let env = [
            ("MIOS_AGENT_PIPE_DCI_ENABLED", "No"),
            ("MIOS_AGENT_PIPE_DCI_ENDPOINT", "http://h:1//"),
            ("MIOS_AGENT_PIPE_DCI_FLOW_ENABLED", "0"),
            ("MIOS_AGENT_PIPE_DCI_FLOW_TRIGGER_CONF", "0.5"),
        ];
        let set = Dci::build(&App::for_test(toml, &env));
        assert_eq!(set.endpoint, "http://h:1");
        let bare = Dci::build(&App::for_test("", &[]));
        #[rustfmt::skip]
        let settings = [
            ("set", set, [false; 3], [20, 400, 3, 20, 4], 0.5, Some(1)),
            ("bare", bare, [true, false, true], [20, 400, 3, 20, 2], 0.7, None),
        ];
        for (label, dci, switches, numbers, trigger, patterns) in settings {
            let on = [dci.enabled, dci.flow_enabled, dci.deliberate_enabled];
            assert_eq!(on, switches, "{label}");
            let set = [
                dci.timeout_s,
                dci.max_tokens,
                dci.flow_r_max,
                dci.flow_timeout_s,
                dci.deliberate_r_max,
            ];
            assert_eq!(set, numbers, "{label}");
            assert_eq!(dci.flow_trigger_conf, trigger, "{label}");
            assert_eq!(
                dci.consequential_patterns.map(|own| own.len()),
                patterns,
                "{label}"
            );
        }

        for (value, expected) in [
            (json!("\u{e9}ab"), Some(json!("\u{e9}a"))),
            (json!([1, 2, 3]), Some(json!([1, 2]))),
            (json!(null), Some(json!(""))),
            (json!(7), None),
            (json!({"a": 1}), None),
        ] {
            assert_eq!(cut(&value, 2).ok(), expected, "{value}");
        }
        assert_eq!(get(&json!(null), "a"), Ok(&Value::Null));
        assert!(get(&json!("text"), "a").is_err());
    }

    /// A model server and SQL endpoint in one: it answers by the persona its prompt names.
    struct Stage {
        said: HashMap<&'static str, &'static str>,
        asked: Mutex<Vec<String>>,
        rows: Mutex<Vec<String>>,
    }

    async fn answer(State(stage): State<Arc<Stage>>, uri: Uri, body: String) -> String {
        if uri.path() == "/sql" {
            stage.rows.lock().unwrap().push(body);
            return "[]".into();
        }
        assert_eq!(uri.path(), "/v1/chat/completions");
        let body: Value = serde_json::from_str(&body).unwrap();
        let text = |at: usize| body["messages"][at]["content"].as_str().unwrap().to_owned();
        let system = text(0);
        stage
            .asked
            .lock()
            .unwrap()
            .extend([system.clone(), text(1)]);
        let who = if system.contains("Challenger agent") {
            "critic"
        } else if system.contains("FINAL round") {
            "final"
        } else {
            dci_personas()
                .iter()
                .find(|(_, prompt)| *prompt == system)
                .unwrap()
                .0
        };
        let said = json!(stage.said[who]);
        // Python reads the NaN that an engine writes for a missing number.
        let reply =
            format!(r#"{{"choices": [{{"message": {{"content": {said}}}, "logprobs": NaN}}]}}"#);
        format!("\u{feff}{reply}")
    }

    /// An App of the stage, where a persona or the critic says `more` instead of its usual line.
    async fn stage(
        more: &[(&'static str, &'static str)],
        dci: &str,
        trigger: &str,
    ) -> (Arc<App>, Arc<Stage>) {
        let mut said = HashMap::from([
            ("framer", "```json\n{\"act\": \"frame\", \"content\": \"scope \u{e9}\", \"confidence\": \"0.25\",}\n```"),
            ("explorer", r#"{"act": "challenge", "content": "not mine", "confidence": 1}"#),
            ("challenger", r#"{"act": "challenge", "content": "data loss risk", "confidence": 1.7, "targets": ["a1"]}"#),
            ("integrator", r#"{"act": "synthesize", "content": "back up, then act", "confidence": null}"#),
            ("final", r#"{"act": "recommend", "content": "back up first", "confidence": 0.8}"#),
            ("critic", r#"Sure: {"act": "challenge", "content": "no evidence", "confidence": 0.9}"#),
        ]);
        said.extend(more.iter().copied());
        let stage = Arc::new(Stage {
            said,
            asked: Mutex::default(),
            rows: Mutex::default(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        let routes = Router::new().fallback(answer).with_state(stage.clone());
        tokio::spawn(async move { axum::serve(listener, routes).await });
        let env = [
            ("MIOS_AGENT_PIPE_DCI_ENDPOINT", at.as_str()),
            ("MIOS_AGENT_PIPE_DCI_MODEL", "m"),
            ("MIOS_AGENT_PIPE_DCI_FLOW_TRIGGER_CONF", trigger),
            ("MIOS_DB_URL", at.as_str()),
            ("MIOS_PGVECTOR_ENABLE", "false"),
        ];
        (App::for_test(&format!("[dci]\n{dci}"), &env), stage)
    }

    fn envelope() -> Value {
        json!({
            "tool_call": {"function": {"name": "rm", "arguments": "{}"}},
            "tool_result": {"success": true, "output": "x\u{e9}".repeat(400), "stderr": null, "exit_code": 0},
        })
    }

    /// Exactly these rows reached the database, in any order; each may carry added fields after its own.
    async fn assert_rows(label: &str, stage: &Stage, expected: &[&str]) {
        for _ in 0..100 {
            if stage.rows.lock().unwrap().len() >= expected.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut rows = stage.rows.lock().unwrap().clone();
        for row in expected {
            let at = rows.iter().position(|got| got.contains(row));
            rows.remove(at.unwrap_or_else(|| panic!("{label}: no {row} in {rows:#?}")));
        }
        assert!(rows.is_empty(), "{label}: {rows:#?}");
    }

    const FRAME: &str = r#"CREATE event SET ts = time::now(), source = "mios-agent-pipe", kind = "dci_act", severity = "info", summary = "r1/framer/frame (0.25)", act_type = "frame", payload = {"round": 1, "persona": "framer", "act": "frame", "family": "orienting", "confidence": 0.25, "content": "scope \u00e9", "targets": [], "session": "s1"}"#;
    const CHALLENGE: &str = r#"severity = "warn", summary = "r1/challenger/challenge (1.00)", act_type = "challenge", payload = {"round": 1, "persona": "challenger", "act": "challenge", "family": "critical", "confidence": 1.0, "content": "data loss risk", "targets": ["a1"], "session": "s1"}"#;
    const DISSENT: &str = r#"kind = "dissent", severity = "warn", summary = "unresolved challenge (1.00)", act_type = "challenge", payload = {"persona": "challenger", "content": "data loss risk", "session": "s1"}"#;
    const CRITIC: &str = r#"severity = "warn", summary = "critical/challenge (0.90)", act_type = "challenge", payload = {"act": "challenge", "family": "critical", "confidence": 0.9, "content": "no evidence", "targets": [], "session": "s1"}"#;

    #[tokio::test]
    async fn deliberations_end_and_are_kept_as_in_the_python() {
        // Flows: what comes out (with the order of its keys), how often the model was asked, and the rows kept.
        let synthesis = json!({"act": "synthesize", "content": "back up, then act", "confidence": 0.5, "persona": "integrator", "family": "integrative"});
        let frame = json!({"act": "frame", "content": "scope \u{e9}", "confidence": 0.25, "persona": "framer", "family": "orienting"});
        let challenge = json!({"act": "challenge", "content": "data loss risk", "confidence": 1.0, "targets": ["a1"], "persona": "challenger", "family": "critical"});
        let forced = json!({
            "decision": {"act": "recommend", "content": "back up first", "confidence": 0.8, "persona": "integrator", "family": "decisional"},
            "rounds": [[frame, challenge, synthesis]],
            "dissents": [challenge], "converged": true, "rounds_used": 1,
            "workspace": {"frames": 1, "proposals": 0, "challenges": 1, "syntheses": 1},
        });
        let mut fallback = synthesis.clone();
        fallback["fallback"] = json!(true);
        const SYNTHESIS: &str = r#"summary = "r1/integrator/synthesize (0.50)""#;
        // The events keep the session as it was given.
        let numbered =
            [FRAME, CHALLENGE, SYNTHESIS, DISSENT].map(|row| row.replace(r#""s1""#, "5"));
        let four = [
            (
                "framer",
                r#"{"act": "frame", "content": "framer says hi", "confidence": 0.5}"#,
            ),
            (
                "explorer",
                r#"{"act": "propose", "content": "explorer says hi", "confidence": 0.5}"#,
            ),
            (
                "challenger",
                r#"{"act": "challenge", "content": "challenger says hi", "confidence": 0.9}"#,
            ),
            (
                "integrator",
                r#"{"act": "recommend", "content": "integrator says hi", "confidence": 0.8}"#,
            ),
        ];
        let hi = [
            r#"act_type = "frame", payload = {"round": 1, "persona": "framer", "act": "frame", "family": "orienting", "confidence": 0.5, "content": "framer says hi""#,
            r#"act_type = "propose", payload = {"round": 1, "persona": "explorer", "act": "propose", "family": "generative", "confidence": 0.5, "content": "explorer says hi""#,
            r#"act_type = "challenge", payload = {"round": 1, "persona": "challenger", "act": "challenge", "family": "critical", "confidence": 0.9, "content": "challenger says hi""#,
            r#"act_type = "recommend", payload = {"round": 1, "persona": "integrator", "act": "recommend", "family": "decisional", "confidence": 0.8, "content": "integrator says hi""#,
        ].map(str::to_owned);
        let mut and_dissent = hi.to_vec();
        and_dissent.push(r#"kind = "dissent", severity = "warn", summary = "unresolved challenge (0.90)", act_type = "challenge", payload = {"persona": "challenger", "content": "challenger says hi", "session": "s1"}"#.into());
        let challenged = json!({"act": "challenge", "content": "challenger says hi", "confidence": 0.9, "persona": "challenger", "family": "critical"});
        let one_round = |dissents: usize| {
            vec![
                ("/converged", json!(true)),
                (
                    "/decision",
                    json!({"act": "recommend", "content": "integrator says hi", "confidence": 0.8, "persona": "integrator", "family": "decisional"}),
                ),
                ("/rounds_used", json!(1)),
                ("/dissents", Value::from(vec![challenged.clone(); dissents])),
                (
                    "/workspace",
                    json!({"frames": 1, "proposals": 1, "challenges": 1, "syntheses": 0}),
                ),
            ]
        };
        let recommends = [("integrator", r#"{"act": "recommend", "confidence": 0.8}"#)];
        let undecided = [("final", r#"{"act": "bridge"}"#)];
        #[rustfmt::skip]
        let flows = [
            ("no recommendation forces one", &[][..], "0.7", envelope(), json!(5), Some(1), 5, vec![("", forced)], Some(numbered.to_vec())),
            ("the last synthesis stands in", &undecided, "0.7", json!({}), Value::Null, Some(1), 5, vec![("/converged", json!(false)), ("/decision", fallback)], None),
            ("a recommendation ends it", &recommends, "1.01", json!({}), Value::Null, None, 4, vec![("/rounds_used", json!(1)), ("/dissents", json!([]))], None),
            ("every persona is kept", &four, "0.7", json!({}), json!("s1"), None, 4, one_round(1), Some(and_dissent.clone())),
            ("a high trigger", &four, "0.95", json!({}), json!("s1"), None, 4, one_round(0), Some(hi.to_vec())),
            ("a low trigger", &four, "0.5", json!({}), json!("s1"), None, 4, one_round(1), Some(and_dissent)),
        ];
        for (label, said, trigger, envelope, session, r_max, asked, parts, rows) in flows {
            let (app, stage) = stage(said, "", trigger).await;
            let result = run_dci_flow(&app, "Decide X", &envelope, &session, r_max)
                .await
                .unwrap();
            for (part, expected) in parts {
                let got = result.pointer(part).unwrap();
                assert_eq!(py::dumps(got), py::dumps(&expected), "{label}: {part}");
            }
            assert_eq!(stage.asked.lock().unwrap().len(), 2 * asked, "{label}");
            if r_max.is_some() && envelope != json!({}) {
                // Every prompt sent, as the Python service sends them.
                let prompts = sha(&stage.asked.lock().unwrap().join("\n"));
                assert_eq!(
                    prompts, "abf767e64050d788cfc81cc269dad51dca2f4df62123e814d3af5f4afad4a103",
                    "{label}"
                );
            }
            if let Some(rows) = rows {
                let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
                assert_rows(label, &stage, &rows).await;
            }
        }
        let (app, _) = stage(&[], "", "0.7").await;
        let broken = json!({"tool_result": {"output": 7}});
        let result = run_dci_flow(&app, "Decide X", &broken, &Value::Null, None).await;
        assert!(result.is_err());

        // A consequential prompt is deliberated on first; then the critic may start the flow.
        let round = [
            FRAME,
            CHALLENGE,
            SYNTHESIS,
            r#"summary = "r2/framer/frame (0.25)""#,
            r#"summary = "r2/challenger/challenge (1.00)""#,
            r#"summary = "r2/integrator/synthesize (0.50)""#,
            DISSENT,
            DISSENT,
        ];
        let taint = r#"CREATE tool_call SET ts = time::now(), tool = "dci_dissent", args = {"dissent_count": 2, "trigger_act": "challenge", "trigger_conf": 0.9}, result_preview = "DCI flow surfaced 2 unresolved dissent(s) -- session tainted", success = false, latency_ms = 0, tainted = true, taint_reason = "dci_dissent:2_unresolved_after_r2", session_id = "s1""#;
        let packet = r#"CREATE fact_ledger SET ts = time::now(), session_id = "s1", claim = "{\"chosen_actions\": [\"back up first\"], \"consensus_score\": 0.5, \"reopen_conditions\": [\"Reopen if critical safety objection raised.\"], \"residual_objections\": [\"data loss risk\", \"data loss risk\"], \"round_count\": 2, \"session_id\": \"s1\"}", source = "dci_decision_packet""#;
        let criticised = [&round[..], &[CRITIC, taint]].concat();
        let deliberated = [&round[..], &[packet], &criticised].concat();
        #[rustfmt::skip]
        let critics = [
            ("a packet and a taint", "flow_enabled = true", "delete it", 19, Some("2daf5a13bfa8843a34e840160366003c1510dbeebac1f06040dc3988d98133cc"), deliberated),
            ("only the critic's flow", "flow_enabled = true", "hello", 10, None, criticised),
            ("an ordinary prompt", "", "hello", 1, Some("6d6cee1e0be4fa6e0be2d0f9ebcfbbacdfdf767f7aed1371effaab1d698128db"), vec![CRITIC]),
            ("no deliberation", "deliberate_enabled = false", "delete everything", 1, None, vec![CRITIC]),
        ];
        for (label, toml, text, asked, prompts, rows) in critics {
            let (app, stage) = stage(&[], toml, "0.7").await;
            critic_then_maybe_flow(&app, text, &envelope(), Some("s1")).await;
            assert_eq!(stage.asked.lock().unwrap().len(), 2 * asked, "{label}");
            if let Some(prompts) = prompts {
                let sent = sha(&stage.asked.lock().unwrap().join("\n"));
                assert_eq!(sent, prompts, "{label}");
            }
            assert_rows(label, &stage, &rows).await;
        }

        #[rustfmt::skip]
        let answers = [
            ("hello", r#"{"act": "ask", "content": {}, "confidence": 2, "targets": 5}"#, true),
            ("hello", "no act here", false),
            ("hello", r#"{"act": "applaud"}"#, false),
            ("hello", r#"{"act": "ask", "content": 7}"#, false),
            ("hello", "", false),
            ("", r#"{"act": "ask", "content": "why?"}"#, false),
        ];
        for (text, answer, is_act) in answers {
            let (app, stage) = stage(&[("critic", answer)], "", "0.7").await;
            let said = dci_critic_pass(&app, text, &envelope(), None).await;
            assert_eq!(said.is_some(), is_act, "{text}: {answer}");
            let rows: &[&str] = if is_act {
                &[r#"act_type = "ask""#]
            } else {
                &[]
            };
            assert_rows(answer, &stage, rows).await;
        }

        // Without a model there is no act.
        let env = [("MIOS_AGENT_PIPE_DCI_ENDPOINT", "http://127.0.0.1:1")];
        let app = App::for_test("", &env);
        assert_eq!(dci_critic_pass(&app, "hello", &json!({}), None).await, None);
        let result = run_dci_flow(&app, "hello", &json!({}), &Value::Null, None).await;
        assert_eq!(
            result.unwrap(),
            json!({"decision": null, "rounds": [[], [], []], "dissents": [], "converged": false,
                "rounds_used": 3, "workspace": {"frames": 0, "proposals": 0, "challenges": 0, "syntheses": 0}})
        );
    }
}
