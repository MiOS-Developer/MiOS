// AI-hint: Runs the tool calls a model asked for (verbs, recipes, skills, MCP tools, code mode, node swarms) with their permission and taint checks, and recovers calls a model wrote as text.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolexec.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec_results.rs, src/mios-rs/mios-agent-pipe/src/routing/codemode.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
//! `tools` is always the request's `tools` list; pass an empty slice when it has none, which allows every known verb name.
use crate::{
    access::{firewall, policy::asks_arbiter},
    app::App,
    ctx,
    dbwrite::{db_create, db_fire_post, tool_call_sql, Create},
    dispatch::dispatch_mios_verb,
    info,
    kernel::config,
    observability::session_events::sanitize_tool_text,
    py,
    routing::{
        aci, chat, codemode,
        dispatch_cmd::build_dispatch_cmd,
        jsonsalvage::{has_half_character, loads_lenient, whole_characters},
        skills::execute_skill,
        swarm::{agent_dag_from_tasks, plan_swarm, respond_agent_dag, SwarmTurn},
        toolcatalogue,
        toolexec_results::{
            extract_fetch_text, first_true, format_tool_error, is_serp_url, is_thin_js_block, regex,
        },
        turn::live_agent_names,
        verbcatalog::{resolve_verb_key, RecipeCatalog, VerbCatalog},
        web_research::src_record,
    },
    server::{enrich, registries::conv_key, settings::Settings},
    transport::mcp_gateway::mcp_call_tool,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    cell::Cell,
    collections::HashSet,
    future::Future,
    sync::{Arc, LazyLock},
    time::Duration,
};

/// `_orch_ctx_var`: the turn the main answer loop is running, set by `native_loop`. Unset in worker loops, which may
/// therefore not start a node swarm. Python's `request` is not here: a client that leaves drops the turn's future.
#[derive(Clone, Debug)]
pub struct OrchCtx {
    pub refined: Option<Value>,
    pub chat_id: String,
    pub model: String,
    pub session_id: Option<String>,
    pub last_user_text: String,
    pub persona_system: String,
}

/// Receives each line of progress as it happens.
pub type Push<'a> = &'a (dyn Fn(&str) + Send + Sync);

// ---- calls written as text -------------------------------------------------------------------

static TOOL_CALL: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?is)<tool_call>\s*(\{.*?\}|\[.*?\])\s*</tool_call>"));

/// The complete `<function=name>` blocks in `text`. The text is read once, so malformed markup stays cheap.
fn xml_calls(text: &str) -> Vec<(String, Value)> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        regex(r"<(?P<close>/?)(?P<kind>function|parameter)(?:=(?P<label>[a-zA-Z0-9_.\-]+))?\s*>")
    });
    struct Open<'t> {
        name: &'t str,
        args: Map<String, Value>,
        /// The open parameter and where its value starts.
        parameter: Option<(&'t str, usize)>,
        valid: bool,
    }
    let mut calls = Vec::new();
    let mut open: Option<Open> = None;
    let mut cursor = 0;
    for token in TOKEN.captures_iter(text) {
        let Some(whole) = token.get(0) else { continue };
        let label = token.name("label").map(|label| label.as_str());
        let closing = !token["close"].is_empty();
        let function = &token["kind"] == "function";
        if let (true, false, Some(name)) = (function, closing, label) {
            open = Some(Open {
                name,
                args: Map::new(),
                parameter: None,
                valid: true,
            });
            cursor = whole.end();
            continue;
        }
        let Some(call) = open.as_mut() else { continue };
        if call.parameter.is_none() && !text[cursor..whole.start()].trim().is_empty() {
            call.valid = false;
        }
        match (function, closing, label) {
            (false, false, Some(label)) => {
                call.valid &= call.parameter.is_none();
                call.parameter = Some((label, whole.end()));
            }
            (false, true, None) => match call.parameter.take() {
                Some((label, start)) => {
                    let value = text[start..whole.start()].trim();
                    call.args.insert(label.to_owned(), value.into());
                }
                None => call.valid = false,
            },
            (true, true, None) => {
                if let Some(call) = open.take() {
                    if call.valid && call.parameter.is_none() {
                        calls.push((call.name.to_owned(), call.args.into()));
                    }
                }
            }
            _ => call.valid = false,
        }
        cursor = whole.end();
    }
    calls
}

/// A call's arguments as an object, also when they came as JSON text; `{}` when they are neither.
fn args_object(args: &Value) -> Value {
    match args {
        Value::Object(_) => args.clone(),
        Value::String(text) => {
            let mut args = loads_lenient(text).unwrap_or_else(|| json!({}));
            // A `Value` holds no NaN or infinity. As text the command line still says what the model wrote; dropped, the
            // tool would run on its default.
            let odd = Cell::new(false);
            let read = py::loads_with(text, char::REPLACEMENT_CHARACTER, |number| {
                odd.set(true);
                number.into()
            });
            if let (Ok(Value::Object(read)), true, Some(args)) =
                (read, odd.get(), args.as_object_mut())
            {
                args.extend(read);
            }
            args
        }
        _ => json!({}),
    }
}

/// One OpenAI tool call; its `arguments` are always JSON text.
fn norm_tool_call(name: &str, args: &Value, index: usize) -> Value {
    json!({
        "id": format!("rescue{index}"),
        "type": "function",
        "function": {"name": name, "arguments": py::dumps_utf8(&args_object(args))},
    })
}

/// The names a model may call: those of the offered tools, else every verb. Only these are taken out of its text.
fn allowed_tool_names(app: &Arc<App>, tools: &[Value]) -> HashSet<String> {
    let offered: HashSet<String> = tools
        .iter()
        .map(|tool| {
            let spec = tool.get("function").filter(|f| f.is_object());
            let name = &spec.unwrap_or(tool)["name"];
            py::str_or_empty(name).trim().to_owned()
        })
        .filter(|name| !name.is_empty())
        .collect();
    if !offered.is_empty() {
        return offered;
    }
    let catalog = app.part::<VerbCatalog>();
    [&catalog.verbs, &catalog.model_name_to_verb]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(|rows| rows.keys().cloned())
        .collect()
}

const ARGUMENT_KEYS: [&str; 4] = ["arguments", "args", "parameters", "input"];

/// Tool calls the model wrote into its answer as text, as OpenAI `tool_calls`; only names it may call.
pub fn rescue_tool_calls(app: &Arc<App>, content: &str, tools: &[Value]) -> Vec<Value> {
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| regex(r"(?is)```(?:json|tool_call|tool)?\s*(\{.*?\}|\[.*?\])\s*```"));
    if !content.contains('{') && !content.contains("<function=") {
        return Vec::new();
    }
    let allowed = allowed_tool_names(app, tools);
    if allowed.is_empty() {
        return Vec::new();
    }
    let may_call = |name: &str| {
        allowed.contains(name)
            || ["mios_recipe__", "mios_skill__", "mcp."]
                .iter()
                .any(|prefix| name.starts_with(prefix))
    };
    let written: Vec<Value> = xml_calls(content)
        .iter()
        .filter(|(name, _)| may_call(name))
        .enumerate()
        .map(|(index, (name, args))| norm_tool_call(name, args, index))
        .collect();
    if !written.is_empty() {
        return written;
    }
    let whole = Some(content.trim()).filter(|text| text.starts_with(['{', '[']));
    [&*TOOL_CALL, &*FENCE]
        .into_iter()
        .flat_map(|pattern| pattern.captures_iter(content))
        .filter_map(|found| Some(found.get(1)?.as_str()))
        .chain(whole)
        .filter_map(loads_lenient)
        .find_map(|item| {
            let nested = item.get("function").filter(|f| f.is_object());
            let (name, args) = match nested.filter(|f| py::truthy(f)) {
                Some(call) => (call.get("name"), call.get("arguments")),
                None => (
                    first_true(&item, &["name", "tool", "tool_name"]),
                    ARGUMENT_KEYS
                        .iter()
                        .filter_map(|key| item.get(key))
                        .find(|args| !args.is_null()),
                ),
            };
            let name = name.map(py::str_or_empty).unwrap_or_default();
            let name = name.trim();
            (!name.is_empty() && may_call(name))
                .then(|| vec![norm_tool_call(name, args.unwrap_or(&Value::Null), 0)])
        })
        .unwrap_or_default()
}

/// Whether `candidate` is a tool request. `marked` says it stood in tool-call markup; otherwise an unknown name counts
/// only with a protocol envelope around it, because ordinary data may hold a name and an input too.
fn is_tool_request(app: &Arc<App>, candidate: &str, tools: &[Value], marked: bool) -> bool {
    if !rescue_tool_calls(app, candidate, tools).is_empty() || !xml_calls(candidate).is_empty() {
        return true;
    }
    let Some(item) = loads_lenient(candidate) else {
        return false;
    };
    let nested = item.get("function").filter(|f| f.is_object());
    let enveloped = match &item["type"] {
        Value::Null => nested.is_some(),
        kind => ["function", "tool_call", "function_call"]
            .iter()
            .any(|known| kind == known),
    };
    let call = nested.unwrap_or(&item);
    let named = first_true(call, &["name", "tool", "tool_name"])
        .and_then(Value::as_str)
        .is_some_and(|name| !name.trim().is_empty());
    let has_args = ARGUMENT_KEYS
        .iter()
        .find_map(|key| call.get(key))
        .is_some_and(|args| !args.is_null());
    (marked || enveloped) && named && has_args
}

/// Whether the text is a tool request that was never run; quoted and fenced examples do not count.
pub fn unfinished_tool_text(app: &Arc<App>, content: &str, tools: &[Value]) -> bool {
    static EXAMPLES: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            regex(r"(?s)```.*?```|~~~.*?~~~|`[^`\n]*`"),
            regex(r"(?m)^\s*>[^\n]*"),
            regex(concat!(
                r#"(?s)"\s*<tool_call>.*?</tool_call>\s*""#,
                r"|'\s*<tool_call>.*?</tool_call>\s*'",
            )),
        ]
    });
    static FUNCTION: LazyLock<Regex> =
        LazyLock::new(|| regex(r"(?s)<function=[a-zA-Z0-9_.\-]+>.*?</function>"));
    let text = EXAMPLES.iter().fold(content.to_owned(), |text, example| {
        example.replace_all(&text, "").into_owned()
    });
    let text = text.trim();
    let mut marked = TOOL_CALL
        .captures_iter(text)
        .filter_map(|found| Some(found.get(1)?.as_str()))
        .chain(FUNCTION.find_iter(text).map(|found| found.as_str()))
        .peekable();
    if marked.peek().is_none() {
        return !text.is_empty() && is_tool_request(app, text, tools, false);
    }
    marked.any(|request| is_tool_request(app, request, tools, true))
}

/// The last tool request written into the reasoning text, or "". Some lanes end a turn with the call in their
/// reasoning and nothing in the answer; that turn is unfinished, not empty.
pub fn tool_text_in_reasoning(app: &Arc<App>, reasoning: &str, tools: &[Value]) -> String {
    static FUNCTION: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            r"(?s)<tool_call>\s*<function=[a-zA-Z0-9_.\-]+>.*?</function>\s*</tool_call>",
            r"|<function=[a-zA-Z0-9_.\-]+>.*?</function>",
        ))
    });
    let mut blocks: Vec<&str> = [&*TOOL_CALL, &*FUNCTION]
        .into_iter()
        .flat_map(|pattern| pattern.find_iter(reasoning))
        .map(|found| found.as_str())
        .collect();
    blocks.sort_by_cached_key(|block| reasoning.rfind(block));
    blocks
        .into_iter()
        .rev()
        .find(|block| unfinished_tool_text(app, block, tools))
        .unwrap_or_default()
        .to_owned()
}

// ---- running calls ---------------------------------------------------------------------------

/// A verb's output shortened to its `max_result_chars`, else to READ_TOOL_ENRICH_CHARS.
pub fn cap_verb_result(app: &Arc<App>, verb: &str, out: &str) -> String {
    let settings = app.part::<Settings>();
    let own = app
        .part::<VerbCatalog>()
        .verbs
        .get(verb)
        .and_then(|row| py::int(row.get("max_result_chars")?))
        .filter(|cap| *cap > 0);
    aci::normalize_output(
        out,
        own.unwrap_or(settings.read_tool_enrich_chars),
        settings.aci_max_lines,
        settings.aci_head_frac,
        verb,
    )
}

/// `asyncio.wait_for`: None when the time is up, and the work is then cancelled.
async fn within<T>(seconds: f64, work: impl Future<Output = T>) -> Option<T> {
    let limit = Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(Duration::MAX);
    tokio::time::timeout(limit, work).await.ok()
}

/// A result as the model reads it: JSON for lists and objects, else its text.
fn result_text(res: &Value) -> String {
    if res.is_object() || res.is_array() {
        py::dumps_utf8(res)
    } else {
        py::str(res)
    }
}

/// What came of one call.
struct Outcome {
    content: String,
    /// False for a call that was skipped.
    attempted: bool,
    /// What the output is announced as; None when it is not.
    label: Option<String>,
}

fn skipped(content: impl Into<String>) -> Outcome {
    Outcome {
        content: content.into(),
        attempted: false,
        label: None,
    }
}

fn ran(label: impl Into<String>, content: impl Into<String>) -> Outcome {
    Outcome {
        content: content.into(),
        attempted: true,
        label: Some(label.into()),
    }
}

/// What all calls of one round share.
struct Round<'a> {
    app: &'a Arc<App>,
    settings: Arc<Settings>,
    session: String,
    /// None in worker loops.
    orch: Option<OrchCtx>,
    push: Push<'a>,
    allow_write: bool,
    /// The current call's arguments when they hold half a character, for which `run` gets one stand-in and this another.
    /// Acting on a stand-in would touch another path or text than the model named, so such a call fails, as it does in
    /// Python.
    garbled: Option<Value>,
}

impl Round<'_> {
    fn announce(&self, what: &str, args: &Value) {
        if py::truthy(args) {
            (self.push)(&format!(" {what} {}", py::dumps_utf8(args)));
        } else {
            (self.push)(&format!(" {what}"));
        }
    }

    /// The failure of a call whose arguments cannot be sent; None when they can.
    fn unsendable(&self) -> Option<Value> {
        self.garbled.as_ref().map(|_| {
            json!({"error": "'utf-8' codec can't encode character in the arguments: surrogates not allowed"})
        })
    }

    /// `unsendable` for `verb`, whose arguments `call` makes. Half a character stops nothing when neither the command
    /// line nor the policy arbiter gets it: in a key given twice, or a parameter the verb does not have.
    fn unsendable_verb(
        &self,
        verb: &str,
        args: &Value,
        call: impl Fn(&Value) -> Value,
    ) -> Option<Value> {
        let (one, other) = (call(args), call(self.garbled.as_ref()?));
        let command = |args: &Value| build_dispatch_cmd(self.app, verb, &mut args.clone());
        let same = match (command(&one), command(&other)) {
            (Ok(Some(one)), Ok(Some(other))) => one == other,
            _ => false,
        };
        let unseen = same && (one == other || !asks_arbiter(self.app, verb, &one));
        self.unsendable().filter(|_| !unseen)
    }

    /// READ_TOOL_ENRICH_CHARS of a result.
    fn head<'t>(&self, text: &'t str) -> &'t str {
        let chars = usize::try_from(self.settings.read_tool_enrich_chars);
        py::head(text, chars.unwrap_or(0))
    }

    async fn run(&self, name: &str, args: &Value) -> Outcome {
        if let Some(skill) = name.strip_prefix("mios_skill__") {
            self.run_skill(skill, args).await
        } else if let Some(recipe) = name.strip_prefix("mios_recipe__") {
            self.run_recipe(recipe, args).await
        } else if name.starts_with("mcp.") {
            self.run_mcp(name, args).await
        } else if name == "code_mode" {
            self.run_code(name, args).await
        } else if name == "dispatch_to_nodes" {
            self.run_nodes(args).await
        } else {
            self.run_verb(name, args).await
        }
    }

    async fn run_skill(&self, skill: &str, args: &Value) -> Outcome {
        if !self.allow_write {
            let shown = if skill.is_empty() { "?" } else { skill };
            return skipped(format!(
                "(skipped skill {shown}: writes disabled this turn)"
            ));
        }
        let label = format!("skill:{skill}");
        self.announce(&format!("🔧 {label}"), args);
        let res = match self.unsendable() {
            Some(failure) => failure,
            None => {
                let work = execute_skill(self.app, skill, args, None);
                within(self.settings.read_tool_enrich_timeout * 2.0, work)
                    .await
                    .unwrap_or_else(|| json!({"error": ""}))
            }
        };
        ran(label, self.head(&result_text(&res)))
    }

    async fn run_recipe(&self, recipe: &str, args: &Value) -> Outcome {
        let key = recipe.replace('_', "-");
        let recipes = self.app.part::<RecipeCatalog>();
        let reads = is_read_only(recipes.recipes.get(&key));
        if !reads && !self.allow_write {
            let shown = if recipe.is_empty() { "?" } else { recipe };
            return skipped(format!("(skipped recipe {shown}: not a read-only tool)"));
        }
        let label = format!("recipe:{recipe}");
        self.announce(&format!("🔧 {label}"), args);
        let call = |args: &Value| {
            let mut params = args.clone();
            let os = params.as_object_mut().and_then(|p| p.shift_remove("os"));
            let mut call = json!({"name": key, "params": params});
            if let Some(os) = os.filter(|os| !os.is_null()) {
                call["os"] = os;
            }
            call
        };
        let res = self.dispatch("os_recipe", args, call, 2.0).await;
        ran(
            label,
            cap_verb_result(self.app, "os_recipe", &result_text(&res)),
        )
    }

    /// Run a verb for `rounds` times the usual limit; a failure comes back as `{"error": ...}`.
    /// `call` makes the verb's arguments from those of the model.
    async fn dispatch(
        &self,
        verb: &str,
        args: &Value,
        call: impl Fn(&Value) -> Value,
        rounds: f64,
    ) -> Value {
        if let Some(failure) = self.unsendable_verb(verb, args, &call) {
            return failure;
        }
        let args = call(args);
        let work = dispatch_mios_verb(self.app, verb, &args, None);
        match within(self.settings.read_tool_enrich_timeout * rounds, work).await {
            Some(Ok(res)) => res,
            Some(Err(why)) => json!({"error": why}),
            None => json!({"error": ""}),
        }
    }

    async fn run_mcp(&self, name: &str, args: &Value) -> Outcome {
        if !self.allow_write {
            return skipped(format!(
                "(skipped MCP tool {name}: writes disabled this turn)"
            ));
        }
        self.announce(&format!("🔧 {name}"), args);
        let res = match self.unsendable() {
            Some(failure) => failure,
            None => {
                let work = mcp_call_tool(self.app, name, args, true);
                within(self.settings.read_tool_enrich_timeout * 2.0, work)
                    .await
                    .unwrap_or_else(|| {
                        json!({
                            "error": "MCP call outcome unknown; reconcile before retrying",
                            "code": -32001,
                            "outcome": "unknown_effect",
                        })
                    })
            }
        };
        let out = result_text(&res);
        self.record_mcp_taint(name, args, !py::truthy(&res["error"]), &out);
        ran(name, self.head(&out))
    }

    /// MCP calls do not pass the verb broker, which records what taints a session. Without this row the firewall would
    /// not stop a high-privilege verb after an MCP tool brought in untrusted content.
    fn record_mcp_taint(&self, tool: &str, args: &Value, success: bool, output: &str) {
        let (tainted, reason) = firewall::classify_verb_taint(self.app, tool, Some(args));
        if !tainted {
            return;
        }
        let row = json!({
            "tool": tool,
            "args": args,
            "result_preview": py::head(&sanitize_tool_text(output), 500),
            "success": success,
            "latency_ms": 0,
            "tainted": true,
            "taint_reason": Some(reason).filter(|reason| !reason.is_empty()),
        });
        db_fire_post(self.app, tool_call_sql(self.app, &row, &self.session));
    }

    async fn run_code(&self, name: &str, args: &Value) -> Outcome {
        if !self.allow_write {
            return skipped("(skipped code_mode: writes disabled this turn)");
        }
        if !self.settings.code_mode_enable {
            return skipped("(skipped code_mode: disabled -- set [code_mode].enable)");
        }
        if self.settings.code_mode_heavy_only && self.orch.is_none() {
            return skipped(
                "(skipped code_mode: heavy-lane-only -- a light worker may not author \
                 code; the heavy orchestrator handles code_mode)",
            );
        }
        let migration = config::section(&config::merged(self.app), "migration");
        if let Err(why) = codemode::sandbox_gate(self.app, &migration) {
            return skipped(py::dumps(
                &json!({"ok": false, "error": why, "sandboxed": true}),
            ));
        }
        self.announce("🧮 code_mode", args);
        let res = self.dispatch(name, args, Value::clone, 4.0).await;
        ran(name, cap_verb_result(self.app, name, &result_text(&res)))
    }

    async fn run_nodes(&self, args: &Value) -> Outcome {
        if !self.allow_write {
            return skipped("(skipped dispatch_to_nodes: writes disabled)");
        }
        let Some(orch) = &self.orch else {
            return skipped("(dispatch_to_nodes unavailable here)");
        };
        if enrich::depth_exhausted(self.app) {
            info!(
                "dispatch_to_nodes: depth {} >= {} -> refusing nested swarm (degrade-closed)",
                enrich::dispatch_depth(),
                self.settings.max_dispatch_depth
            );
            return Outcome {
                content: "(dispatch_to_nodes: maximum fan-out depth reached; continue with the \
                          current agent)"
                    .to_owned(),
                attempted: true,
                label: None,
            };
        }
        let tasks: Vec<Value> = args["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(node_task)
            .collect();
        self.announce(&format!("🛰️ dispatch_to_nodes ({})", tasks.len()), args);
        enrich::enter_dispatch_hop();
        let turn = SwarmTurn {
            streaming: false,
            chat_id: orch.chat_id.clone(),
            model: orch.model.clone(),
            session_id: orch.session_id.clone(),
            last_user_text: orch.last_user_text.clone(),
            persona_system: orch.persona_system.clone(),
            chat_template_kwargs: None,
        };
        let run = async {
            let tasks = match tasks.is_empty() {
                true => plan_swarm(self.app, &orch.last_user_text, &[]).await?,
                false => tasks,
            };
            let live = live_agent_names(self.app).await;
            let dag = agent_dag_from_tasks(self.app, &tasks, Some(&live), true);
            respond_agent_dag(self.app, dag, orch.refined.clone(), turn).await
        };
        let answer = match run.await {
            Ok(response) => completion_text(response).await,
            Err(why) => format!("(dispatch_to_nodes failed: {})", py::head(&why, 160)),
        };
        let answer = Some(answer).filter(|text| !text.is_empty());
        ran(
            "dispatch_to_nodes",
            answer.unwrap_or_else(|| "(the node swarm returned no result)".to_owned()),
        )
    }

    async fn run_verb(&self, name: &str, args: &Value) -> Outcome {
        let key = resolve_verb_key(self.app, name);
        let catalog = self.app.part::<VerbCatalog>();
        let row = catalog.verbs.get(&key).filter(|row| py::truthy(row));
        let Some(row) = row.filter(|row| self.allow_write || is_read_only(Some(row))) else {
            let shown = if name.is_empty() { "?" } else { name };
            return skipped(format!("(skipped {shown}: not a read-only tool)"));
        };
        if let Some(refusal) = self.firewall_block(name, &key).await {
            return skipped(refusal);
        }
        self.announce(&format!("🔧 {name}"), args);
        let url = py::str_or_empty(&args["url"]);
        let mut res = if key == "fetch_page" && is_serp_url(url.trim()) {
            json!({
                "success": false,
                "error": "Refused search-engine SERP URL; call fetch_page on a real target result \
                          URL from web_search instead.",
            })
        } else if let Some(failure) = self.unsendable_verb(&key, args, Value::clone) {
            failure
        } else {
            let limit = toolcatalogue::time_limit(
                self.app,
                Some(row),
                self.settings.read_tool_enrich_timeout * 2.0,
            );
            match within(limit, dispatch_mios_verb(self.app, &key, args, None)).await {
                Some(Ok(res)) if key == "fetch_page" && !url.trim().is_empty() => {
                    self.fuller_page(&key, args, res).await
                }
                Some(Ok(res)) => res,
                Some(Err(why)) => json!({"error": why}),
                None => json!({"error": format!(
                    "{name} took too long; it may still be running. Check before trying it again."
                )}),
            }
        };
        if self.settings.web_enrich_verbs.contains(&key.as_str()) {
            let found = match &res["output"] {
                Value::String(output) => loads_lenient(output),
                _ => Some(res.clone()).filter(Value::is_object),
            };
            if let Some(found) = found {
                if py::truthy(&found["results"]) {
                    src_record(self.app, &found["results"]);
                }
            }
        }
        let parsed = match &res {
            Value::String(text) => loads_lenient(text),
            _ => None,
        };
        if let Some(error) = format_tool_error(parsed.as_ref().unwrap_or(&res)) {
            res = error;
        }
        ran(name, cap_verb_result(self.app, &key, &result_text(&res)))
    }

    /// Why a high-privilege verb must not run in this session; None lets it run.
    async fn firewall_block(&self, name: &str, key: &str) -> Option<String> {
        if self.session.is_empty() || !self.settings.high_privilege_verbs.contains(key) {
            return None;
        }
        let (tainted, chain) = firewall::session_is_tainted(self.app, Some(&self.session)).await;
        if !tainted {
            return None;
        }
        let shown = py::head(&chain, 120);
        let event = json!({
            "source": "mios-agent-pipe",
            "kind": "firewall_block",
            "severity": "high",
            "summary": format!("{key} refused -- session tainted ({shown})"),
            "payload": {"tool": key, "taint_chain": py::head(&chain, 200)},
        });
        let options = Create {
            now_fields: &["ts"],
            ..Create::default()
        };
        db_fire_post(self.app, db_create(self.app, "event", &event, options));
        Some(format!(
            "(firewall_block: {name} refused -- this session is tainted by untrusted content \
             [{shown}]; a high-privilege verb cannot run until the chain is cleared)"
        ))
    }

    /// A page that came back as plain text and is nearly empty or a script wall is fetched again in other formats;
    /// returns the fullest result.
    async fn fuller_page(&self, key: &str, args: &Value, plain: Value) -> Value {
        let format = first_true(args, &["format"]).map_or_else(|| "text".to_owned(), py::str);
        let enough = match self.settings.web_research_min_chars {
            0 => 300,
            chars => usize::try_from(chars).unwrap_or(0),
        };
        let text = extract_fetch_text(&plain);
        let mut longest = py::len(&text);
        if format.trim().to_lowercase() != "text" || (longest >= enough && !is_thin_js_block(&text))
        {
            return plain;
        }
        let mut best = plain;
        for format in ["index-md", "article-md"] {
            let mut again = args.clone();
            again["format"] = format.into();
            let work = dispatch_mios_verb(self.app, key, &again, None);
            let Some(Ok(res)) = within(self.settings.read_tool_enrich_timeout * 2.0, work).await
            else {
                continue;
            };
            let text = extract_fetch_text(&res);
            if py::len(&text) > longest && !is_thin_js_block(&text) {
                longest = py::len(&text);
                best = res;
            }
            if longest >= enough {
                break;
            }
        }
        best
    }
}

/// `permission` of a catalog row is "read".
fn is_read_only(row: Option<&Value>) -> bool {
    row.and_then(|row| row.get("permission"))
        .is_some_and(|permission| py::str(permission).to_lowercase() == "read")
}

/// A task the model wrote for `dispatch_to_nodes`, as the swarm takes it; None without an objective.
fn node_task(task: &Value) -> Option<Value> {
    let objective = py::str(first_true(task, &["objective", "refined_text", "task"])?);
    let objective = objective.trim();
    if objective.is_empty() {
        return None;
    }
    let mut brief = objective.to_owned();
    for (key, intro) in [
        ("output_format", "\n\nReturn: "),
        ("tool_guidance", "\nPrefer tools: "),
        ("boundaries", "\nDo NOT: "),
    ] {
        if let Some(text) = first_true(task, &[key]) {
            brief += intro;
            brief += &py::str(text);
        }
    }
    let node = first_true(task, &["node", "target_agent"]).map(py::str);
    let title = first_true(task, &["title"]).map_or_else(|| objective.to_owned(), py::str);
    Some(json!({
        "target_agent": node.unwrap_or_default(),
        "refined_text": brief,
        "title": py::head(&title, 72),
        "local_state": py::truthy(&task["local_state"]),
        "web": py::truthy(&task["web"]),
    }))
}

/// The answer in a chat completion, "" when there is none.
async fn completion_text(response: axum::response::Response) -> String {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await;
    let body: Value = body
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    py::str_or_empty(&body["choices"][0]["message"]["content"])
}

/// The call's name and its `role: tool` message, still without content.
fn tool_message(call: &Value) -> (String, Value) {
    let name = py::str_or_empty(&call["function"]["name"])
        .trim()
        .to_owned();
    let mut message = json!({"role": "tool"});
    if py::truthy(&call["id"]) {
        message["tool_call_id"] = call["id"].clone();
    }
    if !name.is_empty() {
        message["name"] = name.as_str().into();
    }
    (name, message)
}

/// Answer the calls from this turn's recording, in order, without running anything.
fn replay_tool_calls(calls: &[Value]) -> Vec<Value> {
    let recorded = ctx::get::<chat::ReplayToolQueue>().unwrap_or_default().0;
    calls
        .iter()
        .map(|call| {
            let (name, mut message) = tool_message(call);
            let content = match recorded.pop() {
                Some(row) => {
                    let output = py::str_or_empty(&row["meta"]["output"]);
                    info!("Replayed tool call: {name} -> {}", py::head(&output, 200));
                    output
                }
                None => {
                    format!("(error: no recorded tool call found in replay log for {name})")
                }
            };
            message["content"] = content.into();
            message
        })
        .collect()
}

/// Store the calls and their results, for `replay_tool_calls`.
fn record_tool_calls(app: &Arc<App>, session: &str, calls: &[Value], messages: &[Value]) {
    for (call, message) in calls.iter().zip(messages) {
        let (name, _) = tool_message(call);
        let output = py::str_or_empty(&message["content"]);
        let success = !output.starts_with("(skipped") && !output.starts_with("(firewall_block");
        let row = json!({
            "id": format!("session:tool:{}", py::head(&py::uuid_hex(), 24)),
            "kind": "tool_io",
            "owui_chat_id": session,
            "meta": {
                "tool": name,
                "args": args_object(&call["function"]["arguments"]),
                "output": output,
                "success": success,
            },
        });
        let options = Create {
            now_fields: &["ts"],
            passport_sign: false,
            ..Create::default()
        };
        db_fire_post(app, db_create(app, "session", &row, options));
        info!("Recorded tool call in session: {name}");
    }
}

/// Run the calls in order. Returns one `role: tool` message for each, and whether any call was attempted (not skipped).
pub fn exec_tool_calls<'a>(
    app: &'a Arc<App>,
    tcs: &'a [Value],
    push: Push<'a>,
    allow_write: bool,
) -> BoxFuture<'a, (Vec<Value>, bool)> {
    Box::pin(async move {
        if ctx::get::<chat::ReplayActive>().is_some_and(|replay| replay.0) {
            return (replay_tool_calls(tcs), true);
        }
        let orch = ctx::get::<OrchCtx>();
        let mut round = Round {
            app,
            settings: app.part(),
            session: orch
                .as_ref()
                .and_then(|orch| orch.session_id.clone())
                .filter(|session| !session.is_empty())
                .unwrap_or_else(conv_key),
            orch,
            push,
            allow_write,
            garbled: None,
        };
        let outer = ctx::set(chat::InExecToolCalls(true));
        let mut messages = Vec::with_capacity(tcs.len());
        let mut attempted = false;
        for call in tcs {
            let (name, mut message) = tool_message(call);
            let written = &call["function"]["arguments"];
            let args = args_object(written);
            round.garbled = written
                .as_str()
                .filter(|text| has_half_character(text))
                .map(|text| args_object(&whole_characters(text).replace(r"\ufffd", "?").into()));
            let outcome = round.run(&name, &args).await;
            if let Some(label) = &outcome.label {
                push(&format!("\n\n🤝 {label} output:\n{}\n", outcome.content));
            }
            attempted |= outcome.attempted;
            message["content"] = outcome.content.into();
            messages.push(message);
        }
        if ctx::get::<chat::RecordActive>().is_some_and(|record| record.0)
            && !round.session.is_empty()
        {
            record_tool_calls(app, &round.session, tcs, &messages);
        }
        ctx::reset(outer);
        (messages, attempted)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn tools(names: &[&str]) -> Vec<Value> {
        names
            .iter()
            .map(|name| json!({"type": "function", "function": {"name": name}}))
            .collect()
    }

    fn call(name: &str, args: Value) -> Value {
        json!({"id": "c1", "function": {"name": name, "arguments": args}})
    }

    /// Runs one call and returns its content, whether it was attempted, and what was pushed.
    async fn exec(app: &Arc<App>, call: Value, allow_write: bool) -> (String, bool, String) {
        let pushed = Mutex::new(String::new());
        let push = |line: &str| pushed.lock().unwrap().push_str(line);
        let calls = std::slice::from_ref(&call);
        let (mut messages, attempted) = exec_tool_calls(app, calls, &push, allow_write).await;
        let content = messages[0]["content"].take();
        let mut linked = json!({"role": "tool", "tool_call_id": "c1", "content": null});
        if call["function"]["name"] != "" {
            linked["name"] = call["function"]["name"].clone();
        }
        assert_eq!(messages, [linked]);
        let content = content.as_str().unwrap().to_owned();
        (content, attempted, pushed.into_inner().unwrap())
    }

    const XML: &str = "<tool_call>\n<function=read_it>\n<parameter=query>\nfacts\n</parameter>\n</function>\n</tool_call>";
    const BLOB: &str = r#"<tool_call>{"name": "read_it", "arguments": {"query": "x"}}</tool_call>"#;

    #[test]
    fn calls_written_as_text_are_told_from_examples_and_data() {
        let app = App::for_test(
            "[verbs]\n_defaults.section = \"T\"\ndelete_file = {}\n",
            &[],
        );
        let offered = tools(&["web_search", "web_extract"]);
        let search = |args| vec![("web_search", args)];
        for (text, tools, calls) in [
            (
                "Sure.\n<function=web_search>\n<parameter=query>mios refactor</parameter>\n</function>",
                &offered[..],
                search(r#"{"query": "mios refactor"}"#),
            ),
            (
                "<function=web_search></function><function=no></function><function=web_extract></function>",
                &offered,
                vec![("web_search", "{}"), ("web_extract", "{}")],
            ),
            (
                "Here:\n```json\n{\"name\": \"web_search\", \"arguments\": {\"query\": \"é\"}}\n```",
                &offered,
                search(r#"{"query": "é"}"#),
            ),
            (
                r#"so <tool_call>{"name": "web_extract", "arguments": {"url": "http://e"}}</tool_call>"#,
                &offered,
                vec![("web_extract", r#"{"url": "http://e"}"#)],
            ),
            (
                r#"{"function": {"name": "web_search", "arguments": "{\"query\": \"blob\"}"}}"#,
                &offered,
                search(r#"{"query": "blob"}"#),
            ),
            (
                r#"{"name": "web_search", "arguments": "not json at all"}"#,
                &offered,
                search("{}"),
            ),
            (
                "I'll call it.\n\n```json\n{\"tool\": \"web_search\", \"args\": {\"query\": \"q\"}}\n```",
                &offered,
                search(r#"{"query": "q"}"#),
            ),
            (
                "I'll call it.\n```json\n{\"tool\": \"mcp.x\", \"args\": {\"n\": 1}}\n```",
                &offered,
                vec![("mcp.x", r#"{"n": 1}"#)],
            ),
            // Only the offered tools count, and every verb when none were offered.
            (r#"{"name": "delete_file", "arguments": {}}"#, &offered, vec![]),
            (
                r#"{"name": "delete_file", "arguments": {}}"#,
                &[],
                vec![("delete_file", "{}")],
            ),
            (
                "```json\n{\"name\": \"delete_file\", \"arguments\": {}}\n```",
                &offered,
                vec![],
            ),
            (
                "```json\n{\"name\": \"rm_rf_everything\", \"arguments\": {}}\n```",
                &offered,
                vec![],
            ),
            ("just a normal answer, nothing to call here.", &offered, vec![]),
            ("<function=web_search>unexpected text</function>", &offered, vec![]),
            (
                "<function=web_search><parameter=q>x</function>",
                &offered,
                vec![],
            ),
        ] {
            let calls: Vec<Value> = calls
                .iter()
                .enumerate()
                .map(|(index, (name, args))| {
                    json!({"id": format!("rescue{index}"), "type": "function",
                        "function": {"name": name, "arguments": args}})
                })
                .collect();
            let offers = tools.len();
            assert_eq!(rescue_tool_calls(&app, text, tools), calls, "{offers} offered: {text}");
        }
        let start = std::time::Instant::now();
        for (open, repeated) in [
            ("<function=web_search>", "<parameter=query>x</parameter>"),
            ("", "<function=-><parameter=->"),
        ] {
            let bad = open.to_owned() + &repeated.repeat(10_000);
            assert!(
                rescue_tool_calls(&app, &bad, &offered).is_empty(),
                "{repeated}"
            );
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "malformed markup"
        );

        let offered = tools(&["read_it"]);
        for text in [
            BLOB,
            "<function=read_it><parameter=query>x</parameter></function>",
            &format!("The source was fetched.\n{BLOB}"),
        ] {
            assert!(unfinished_tool_text(&app, text, &offered), "{text}");
        }
        for args in ["{}", r#"{"query": "facts"}"#] {
            let bare = format!(r#"{{"name": "read_it", "arguments": {args}}}"#);
            assert!(unfinished_tool_text(&app, &bare, &offered), "{bare}");
            assert!(!unfinished_tool_text(&app, &bare, &[]), "{bare}");
        }
        for (text, unfinished) in [
            (
                r#"{"type": "function", "function": {"name": "unknown", "arguments": {}}}"#,
                true,
            ),
            (
                r#"{"type": "tool_call", "name": "unknown", "arguments": {}}"#,
                true,
            ),
            (
                r#"{"type": "function_call", "name": "unknown", "arguments": "{}"}"#,
                true,
            ),
            (
                r#"{"function": {"name": "unknown", "arguments": {}}}"#,
                true,
            ),
            (
                r#"<tool_call>{"name":"unknown","input":"data"}</tool_call>"#,
                true,
            ),
            ("", false),
            ("The measured result is 42.", false),
            ("La réponse est vérifiée.", false),
            (&format!("```xml\n{BLOB}\n```"), false),
            (&format!("> {BLOB}"), false),
            (&format!("\"{BLOB}\""), false),
            (&format!("This syntax `{BLOB}` is an example."), false),
            (r#"{"name": "sensor", "value": 42}"#, false),
            (r#"{"name": "ordinary", "input": {"value": 42}}"#, false),
            (
                r#"{"name": "ordinary", "parameters": {"value": 42}}"#,
                false,
            ),
            (r#"{"name": "ordinary", "arguments": {"value": 42}}"#, false),
            (r#"{"name": "ordinary", "args": {"value": 42}}"#, false),
            (
                r#"{"type": "object", "name": "ordinary", "input": "data"}"#,
                false,
            ),
            (
                r#"{"name": "ordinary", "type": [], "input": "data"}"#,
                false,
            ),
        ] {
            for tools in [&offered[..], &[]] {
                assert_eq!(
                    unfinished_tool_text(&app, text, tools),
                    unfinished,
                    "{} offered: {text}",
                    tools.len()
                );
            }
        }
        for (reasoning, request) in [
            (
                &*format!("We need live data. Let me search: \"current facts\".\n{XML}"),
                XML,
            ),
            (&format!("first\n{XML}\nthen\n{BLOB}"), BLOB),
            (&format!("first\n{BLOB}\nthen\n{XML}"), XML),
            ("", ""),
            ("Jupiter has the most moons.", ""),
            ("The tag <function> is only named here.", ""),
        ] {
            let found = tool_text_in_reasoning(&app, reasoning, &offered);
            assert_eq!(found, request, "{reasoning}");
            assert_eq!(
                unfinished_tool_text(&app, &found, &offered),
                !found.is_empty(),
                "{reasoning}"
            );
        }
    }

    #[test]
    fn a_number_json_has_not_reaches_the_command_as_its_text() {
        for (written, read) in [
            (
                r#"{"d": NaN, "e": {"f": NaN}}"#,
                json!({"d": "nan", "e": {"f": "nan"}}),
            ),
            (
                r#"{"d": -Infinity, "e": {"f": 1e400}, "t": "NaN"}"#,
                json!({"d": "-inf", "e": {"f": "inf"}, "t": "NaN", "f": 1}),
            ),
            // Python repairs a broken text first, and that makes it null.
            (r#"{"d": NaN,}"#, json!({"d": null})),
            (
                r#"{"d": 2e0, "n": 12345678901234567890123}"#,
                json!({"d": 2.0, "n": "12345678901234567890123"}),
            ),
        ] {
            assert_eq!(args_object(&written.into()), read, "{written}");
        }
    }

    #[tokio::test]
    async fn calls_run_or_are_refused_as_their_permission_says() {
        const TOML: &str = r#"
            [ai]
            hitl_arbiter_fail = "open"
            hitl_arbiter_url = "http://127.0.0.1:1"
            [code_mode]
            enable = true
            [verbs]
            _defaults.section = "Test"
            web_search = {cmd = "search {query!}", permission = "read"}
            web_extract = {cmd = "extract {url!}", permission = "read", max_result_chars = 4000}
            fetch_page = {cmd = "fetch {url!}", permission = "read"}
            view = {cmd = "cat {path}", permission = "read"}
            delete_file = {cmd = "delete", permission = "write"}
            tap = {cmd = "tap", permission = "interactive"}
            os_recipe.permission = "read"
            [recipes]
            disk-space.permission = "read"
            shut-down.permission = "write"
        "#;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("launcher.sock");
        let broker = tokio::net::UnixListener::bind(&socket).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = broker.accept().await {
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let cmd = line.strip_prefix("CAPTURE_JSON: ").unwrap().trim_end();
                log.lock().unwrap().push(cmd.to_owned());
                // Long enough that a page is not fetched again in another format.
                let reply = json!({"stdout": "found ".repeat(60), "exit_code": 0});
                let _ = stream.write_all(reply.to_string().as_bytes()).await;
            }
        });
        let env = [
            ("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap()),
            ("PATH", dir.path().to_str().unwrap()),
        ];
        let app = App::for_test(TOML, &env);

        for (name, args, command) in [
            (
                "web_search",
                json!(r#"{"query": "unique_query"}"#),
                "search unique_query",
            ),
            (
                "mios_recipe__disk_space",
                json!("{}"),
                "mios-os-recipe --json disk-space",
            ),
            (
                "mios_recipe__disk_space",
                json!(r#"{"os":"windows","path":"C:\\MiOS"}"#),
                r"mios-os-recipe --json --os windows disk-space path='C:\MiOS'",
            ),
            (
                "fetch_page",
                json!({"url": "https://weather.gc.ca/city/pages/on-143_metric_e.html"}),
                "fetch https://weather.gc.ca/city/pages/on-143_metric_e.html",
            ),
        ] {
            let (content, attempted, _) = exec(&app, call(name, args), false).await;
            assert!(
                attempted && content.contains("found found"),
                "{name}: {content}"
            );
            let commands = std::mem::take(&mut *asked.lock().unwrap());
            assert_eq!(commands, [command], "{name}");
        }
        for (name, want) in [
            (
                "mios_skill__tidy",
                "(skipped skill tidy: writes disabled this turn)",
            ),
            (
                "mcp.web.open",
                "(skipped MCP tool mcp.web.open: writes disabled this turn)",
            ),
            (
                "code_mode",
                "(skipped code_mode: writes disabled this turn)",
            ),
            (
                "dispatch_to_nodes",
                "(skipped dispatch_to_nodes: writes disabled)",
            ),
            ("delete_file", "(skipped delete_file: not a read-only tool)"),
            (
                "no_such_verb",
                "(skipped no_such_verb: not a read-only tool)",
            ),
            ("", "(skipped ?: not a read-only tool)"),
            (
                "mios_recipe__shut_down",
                "(skipped recipe shut_down: not a read-only tool)",
            ),
        ] {
            let got = exec(&app, call(name, json!({})), false).await;
            assert_eq!(got, (want.to_owned(), false, String::new()), "{name}");
            assert!(
                asked.lock().unwrap().is_empty(),
                "{name:?} reached the broker"
            );
        }
        let got = exec(&app, call("dispatch_to_nodes", json!({})), true).await;
        assert_eq!(got.0, "(dispatch_to_nodes unavailable here)");
        for url in [
            "https://search.brave.com/search?q=weather+Toronto",
            "https://html.duckduckgo.com/html/?q=weather+Toronto",
            "https://lite.duckduckgo.com/lite/?q=weather+Toronto",
            "https://www.google.com/search?q=weather+Toronto",
        ] {
            let page = call("fetch_page", json!({ "url": url }));
            let (content, attempted, pushed) = exec(&app, page, false).await;
            let error = &serde_json::from_str::<Value>(&content).unwrap()["error"];
            assert_eq!(error["code"], "tool_execution_failed", "{url}");
            let why = error["message"].as_str().unwrap();
            assert!(why.starts_with("Refused search-engine SERP URL"), "{why}");
            assert!(attempted, "{url}");
            let shown = format!(
                " 🔧 fetch_page {{\"url\": \"{url}\"}}\n\n🤝 fetch_page output:\n{content}\n"
            );
            assert_eq!(pushed, shown);
            assert!(asked.lock().unwrap().is_empty(), "{url} reached the broker");
        }
        // Half a character in the arguments stops a call; a whole one written in halves does not.
        let halves = [
            (r#"{"path": "/a\ud83d"}"#, true),
            (r#"{"path": "/a\ud83d\ude00 \\ud83d"}"#, false),
        ];
        // Nor does one the command line does not show; Python runs that call too.
        for args in [
            r#"{"path": "/b", "note": "\ud83d"}"#,
            r#"{"path": "/a\ud83d", "path": "/b"}"#,
            r#"{"path": "/b", "\ud83d": 1}"#,
        ] {
            asked.lock().unwrap().clear();
            exec(&app, call("view", json!(args)), true).await;
            assert_eq!(*asked.lock().unwrap(), ["cat /b"], "{args}");
        }
        // The arbiter would get this one.
        asked.lock().unwrap().clear();
        let gated = call("tap", json!(r#"{"note": "\ud83d"}"#));
        let refused = exec(&app, gated, true).await.0;
        assert!(refused.contains("surrogates not allowed"), "{refused}");
        assert!(asked.lock().unwrap().is_empty());
        for name in ["view", "mios_recipe__x", "mios_skill__x", "mcp.a.b"] {
            for (args, stopped) in halves {
                asked.lock().unwrap().clear();
                let got = exec(&app, call(name, json!(args)), true).await;
                let refused = got.0.contains("surrogates not allowed");
                assert_eq!(refused, stopped, "{name} {got:?}");
                let ran = name.starts_with("view") || name.starts_with("mios_recipe");
                assert_eq!(
                    asked.lock().unwrap().len(),
                    usize::from(ran && !stopped),
                    "{name} {args}"
                );
            }
        }
        asked.lock().unwrap().clear();
        // A lane that sends the arguments as an object had its whole numbers beyond 64 bits rounded on the way in.
        for name in ["view", "mios_recipe__x", "mios_skill__x"] {
            let got = exec(&app, call(name, json!({"path": [1e20]})), true).await;
            assert!(got.0.contains(crate::dispatch::INEXACT), "{name} {got:?}");
            assert!(asked.lock().unwrap().is_empty(), "{name}");
        }

        let orch = OrchCtx {
            refined: None,
            chat_id: "chat".into(),
            model: "m".into(),
            session_id: Some("s1".into()),
            last_user_text: "hi".into(),
            persona_system: String::new(),
        };
        let unsandboxed =
            "{\"ok\": false, \"error\": \"podman not on PATH -- sandbox unavailable; \
                           refusing to run model code\", \"sandboxed\": true}";
        let disabled = "(skipped code_mode: disabled -- set [code_mode].enable)";
        for (config, main_loop, want) in [
            ("", true, disabled),
            ("", false, disabled),
            (
                "enable = true",
                false,
                "(skipped code_mode: heavy-lane-only -- a light worker may not author code; the \
                 heavy orchestrator handles code_mode)",
            ),
            ("enable = true", true, unsandboxed),
            ("enable = true\nheavy_lane_only = false", false, unsandboxed),
        ] {
            let app = App::for_test(&format!("[code_mode]\n{config}"), &env);
            let got = ctx::scope(async {
                if main_loop {
                    ctx::set(orch.clone());
                }
                exec(&app, call("code_mode", json!({})), true).await
            });
            let want = (want.to_owned(), false, String::new());
            assert_eq!(got.await, want, "{config:?} {main_loop}");
        }

        ctx::scope(async {
            ctx::set(chat::ReplayActive(true));
            ctx::set(chat::ReplayToolQueue(chat::ReplayQueue::new(vec![
                json!({"kind": "tool_io", "meta": {"output": "first"}}),
            ])));
            let calls = [
                call(" view ", json!({"path": "x"})),
                json!({"function": {"name": "b"}}),
            ];
            let (messages, attempted) = exec_tool_calls(&app, &calls, &|_| {}, true).await;
            assert!(attempted);
            assert_eq!(
                messages,
                [
                    json!({"role": "tool", "tool_call_id": "c1", "name": "view", "content": "first"}),
                    json!({"role": "tool", "name": "b",
                        "content": "(error: no recorded tool call found in replay log for b)"}),
                ]
            );
        })
        .await;
        assert_eq!(asked.lock().unwrap().len(), 0, "refused or replayed");

        for (verb, chars, cut) in [
            ("web_search", 1500, None),
            ("web_search", 3000, Some("1500 characters OMITTED")),
            ("web_search", 5000, Some("3500 characters OMITTED")),
            ("web_extract", 4000, None),
            ("web_extract", 5000, Some("1000 characters OMITTED")),
            ("no_such_verb", 3000, Some("1500 characters OMITTED")),
        ] {
            let text = "x".repeat(chars);
            let shown = cap_verb_result(&app, verb, &text);
            match cut {
                None => assert_eq!(shown, text, "{verb}"),
                Some(cut) => {
                    assert!(shown.contains(&format!("{verb}: {cut}")), "{shown}");
                    assert!(shown.len() < text.len(), "{verb} {chars}");
                }
            }
        }
        for (task, brief) in [
            (
                json!({"objective": " Find it ", "output_format": "a list", "boundaries": "guess",
                    "node": "n1", "web": 1}),
                Some(json!({"target_agent": "n1",
                    "refined_text": "Find it\n\nReturn: a list\nDo NOT: guess",
                    "title": "Find it", "local_state": false, "web": true})),
            ),
            (json!({"title": "no objective"}), None),
            (json!("text"), None),
        ] {
            assert_eq!(node_task(&task), brief, "{task}");
        }
        assert_eq!(within(5.0, async { 1 }).await, Some(1));
        assert_eq!(within(0.01, std::future::pending::<()>()).await, None);
    }
}
