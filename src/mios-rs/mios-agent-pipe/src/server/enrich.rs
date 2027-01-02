// AI-hint: Request helpers shared by the turn's stages: trace spans, the limit on nested dispatches, live and stored context for a prompt, embeddings, endpoint locality and the plan handler for DAGs.
// AI-related: usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/observability/trace.rs, src/mios-rs/mios-agent-pipe/src/routing/hopbudget.rs, src/mios-rs/mios-agent-pipe/src/server/registries.rs
use crate::{
    app::{App, Part},
    context::grounding::get_client_env,
    ctx, dispatch, http,
    kernel::{
        config::{env_str, toml_section, Config},
        httpclient, outbound,
    },
    lifecycle::capreg,
    observability::trace::{Span, SpanId, TraceId, Tracer},
    py,
    routing::{
        agentreg::AgentRegistry, conductor, dag_exec, embedgate, hopbudget, jsonsalvage,
        routing::RoutingDomains, toolcatalogue, toolexec, verbcatalog::VerbCatalog,
    },
    server::settings::Settings,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeSet, HashSet},
    net::{Ipv4Addr, Ipv6Addr},
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError},
    time::Duration,
};

/// Request header: how many dispatches deep the caller is.
pub const HOP_HEADER: &str = "X-MiOS-Hop";
/// Request header: the ids of the agents the request came through, separated by commas.
pub const VIA_HEADER: &str = "X-MiOS-Via";
/// Request header: the turn that collects the sources a sub-request finds.
pub const SRC_TURN_HEADER: &str = "X-MiOS-Turn";

/// The usual `prefix` of `embed_one`.
pub const SEARCH_QUERY: &str = "search_query: ";

/// `_routed_domain_var`: the routing domain chosen for this turn. Read it with `routed_domain`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedDomain(pub Option<String>);

/// `_routed_domain_var.get(None)`
pub fn routed_domain() -> Option<String> {
    ctx::get::<RoutedDomain>().and_then(|domain| domain.0)
}

/// `_dispatch_depth_var`
#[derive(Clone)]
struct DispatchDepth(i64);

/// `_via_chain_var`
#[derive(Clone)]
struct ViaChain(String);

/// `_ALLOWLIST_HOSTS`: hosts whose content is trusted, from the environment, else `[security].allowlist_hosts`.
/// Empty when any entry is malformed.
pub struct AllowlistHosts(pub BTreeSet<String>);

impl Part for AllowlistHosts {
    fn build(app: &App) -> Self {
        let set = env_str(app, "MIOS_SECURITY_ALLOWLIST_HOSTS", "");
        AllowlistHosts(if set.trim().is_empty() {
            parse_allowlist_hosts(&toml_section(app, "security")["allowlist_hosts"])
        } else {
            parse_allowlist_hosts(&Value::String(set))
        })
    }
}

/// The hosts of a list, or of a text separated by commas, in lower case; none at all when one is malformed.
fn parse_allowlist_hosts(value: &Value) -> BTreeSet<String> {
    let entries: Vec<Option<&str>> = match value {
        Value::String(text) => text
            .split(',')
            .filter(|entry| !entry.trim().is_empty())
            .map(Some)
            .collect(),
        Value::Array(rows) => rows.iter().map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let hosts: Option<BTreeSet<String>> = entries
        .into_iter()
        .map(|entry| Some(entry?.trim().to_lowercase()).filter(|host| is_host(host)))
        .collect();
    hosts.unwrap_or_default()
}

/// Whether a lower-case text is an IP address or a DNS name.
fn is_host(host: &str) -> bool {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$")
            .unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    if host.contains(|c: char| c.is_whitespace() || c == '/' || c == '@') {
        return false;
    }
    let (address, zone) = host.split_once('%').unwrap_or((host, "0"));
    let v6 = address.parse::<Ipv6Addr>().is_ok() && !zone.is_empty() && !zone.contains('%');
    if v6 || host.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
    py::len(host) <= 253
        && labels
            .iter()
            .all(|label| label.len() <= 63 && LABEL.is_match(label))
        // Four numbers that are not an address are a mistyped one.
        && !(labels.len() == 4 && labels.iter().all(|label| is_digits(label)))
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// The request's trace id; "" when untraced.
pub fn current_trace_id() -> String {
    ctx::get::<TraceId>().unwrap_or_default().0
}

/// An open span, the parent of spans opened while it is held. Dropped without `ok` or `fail` (an early
/// return or a cancelled task) it is recorded as an error. Does nothing when the request is not traced.
#[must_use = "the span ends when this is dropped"]
pub struct OpenSpan(Option<HeldSpan>);

struct HeldSpan {
    tracer: Arc<Tracer>,
    span: Span,
    outer: Option<SpanId>,
}

impl OpenSpan {
    pub fn ok(mut self) {
        self.close("ok", "");
    }

    /// `kind` names the error, as the exception's class does in Python; never its text.
    pub fn fail(mut self, kind: &str) {
        self.close("error", kind);
    }

    fn close(&mut self, status: &str, error: &str) {
        if let Some(mut held) = self.0.take() {
            held.span.finish(status, error);
            ctx::reset(held.outer);
            held.tracer.record(&held.span);
        }
    }
}

impl Drop for OpenSpan {
    fn drop(&mut self) {
        self.close("error", "CancelledError");
    }
}

/// `async with _trace_span(name, **attrs)`: hold the result for as long as the work runs.
pub fn trace_span(app: &Arc<App>, name: &str, attrs: Map<String, Value>) -> OpenSpan {
    let trace_id = current_trace_id();
    let tracer = app.part::<Tracer>();
    if trace_id.is_empty() || !tracer.enabled {
        return OpenSpan(None);
    }
    let parent = ctx::get::<SpanId>().unwrap_or_default();
    let span = tracer.start_span(name, &trace_id, &parent.0, attrs);
    let outer = ctx::set(SpanId(span.span_id.clone()));
    OpenSpan(Some(HeldSpan {
        tracer,
        span,
        outer,
    }))
}

/// `_traced_stage(name)`: run one stage of the turn in a span of its own.
pub fn traced_stage<'a, T: Send + 'a>(
    app: &'a Arc<App>,
    name: &'a str,
    work: BoxFuture<'a, T>,
) -> BoxFuture<'a, T> {
    Box::pin(async move {
        let span = trace_span(app, name, Map::new());
        let result = work.await;
        span.ok();
        result
    })
}

/// The part of a URL between its scheme and its path.
fn authority(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or_default()
}

/// The host of `host:port`, in lower case and without the brackets of an IPv6 address.
fn host_of(authority: &str) -> String {
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host);
    host.trim_matches(['[', ']']).to_lowercase()
}

/// True for an endpoint on another machine; false for an empty one.
pub fn is_remote_endpoint(ep: &str) -> bool {
    let host = host_of(authority(ep.trim()));
    !["localhost", "127.0.0.1", "::1", "0.0.0.0", ""].contains(&host.as_str())
}

/// Whether a URL stays on the operator's own machines and networks; an empty one does.
fn is_local_endpoint(url: &str) -> bool {
    let host = host_of(authority(url).rsplit('@').next().unwrap_or_default());
    let named = host.is_empty()
        || ["localhost", "0.0.0.0", "::1", "host.containers.internal"].contains(&host.as_str())
        || host.starts_with("127.")
        || !host.contains(['.', ':'])
        || [".ts.net", ".local", ".internal"]
            .iter()
            .any(|end| host.ends_with(end));
    if named {
        return true;
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 || !parts.iter().all(|part| is_digits(part)) {
        return false;
    }
    let number = |at: usize| parts[at].parse::<u32>().unwrap_or(u32::MAX);
    matches!(
        (number(0), number(1)),
        (10, _) | (192, 168) | (172, 16..=31) | (100, 64..=127)
    )
}

/// Whether an agent's endpoint is probed before use: it is remote or its entry sets `health_gate`.
pub fn should_health_probe(cfg: &Value) -> bool {
    py::truthy(&cfg["health_gate"]) || is_remote_endpoint(&py::str_or_empty(&cfg["endpoint"]))
}

/// How many dispatches deep this context is; 0 at the start of a turn.
pub fn dispatch_depth() -> i64 {
    ctx::get::<DispatchDepth>().map_or(0, |depth| depth.0)
}

/// Go one deeper in this context and the tasks started from it. Call it once before each fan-out.
pub fn enter_dispatch_hop() -> i64 {
    let depth = dispatch_depth() + 1;
    ctx::set(DispatchDepth(depth));
    depth
}

/// True when no further fan-out is allowed: the turn must then use a single agent.
pub fn depth_exhausted(app: &Arc<App>) -> bool {
    hopbudget::depth_exhausted(dispatch_depth(), app.part::<Settings>().max_dispatch_depth)
}

fn via_chain() -> String {
    ctx::get::<ViaChain>().map_or_else(String::new, |chain| chain.0)
}

/// `HOP_HEADER` and `VIA_HEADER` for a request to another agent.
pub fn hop_via_headers(app: &Arc<App>) -> Vec<(String, String)> {
    let chain = hopbudget::append_via(&via_chain(), &app.part::<Settings>().a2a_self_id);
    vec![
        (HOP_HEADER.to_owned(), (dispatch_depth() + 1).to_string()),
        (VIA_HEADER.to_owned(), chain),
    ]
}

/// Take over the depth and chain of an incoming request, from its `HOP_HEADER` and `VIA_HEADER`.
/// A chain that already has this agent in it allows no further fan-out.
pub fn seed_hop_from_headers(app: &Arc<App>, hop: Option<&str>, via: Option<&str>) {
    if let Some(hop) = hop.filter(|hop| !hop.trim().is_empty()) {
        ctx::set(DispatchDepth(hopbudget::seed_depth(hop)));
    }
    let via = via.unwrap_or_default().trim();
    ctx::set(ViaChain(via.to_owned()));
    let settings = app.part::<Settings>();
    if hopbudget::is_loop(via, &settings.a2a_self_id) {
        ctx::set(DispatchDepth(
            settings.max_dispatch_depth.max(dispatch_depth()),
        ));
        crate::warning!(
            "loop guard: self-id {} already in Via {} -> degrade-closed (single-agent, no fan-out)",
            settings.a2a_self_id,
            py::repr_str(via)
        );
    }
}

/// The person this request is for, by name, else by e-mail address.
pub fn turn_tenant() -> Option<String> {
    let env = get_client_env();
    let owner = [&env["user_name"], &env["user_email"]]
        .into_iter()
        .find(|field| py::truthy(field))
        .map(py::str)?;
    Some(owner.trim().to_owned()).filter(|owner| !owner.is_empty())
}

/// A time limit in seconds, as `asyncio.wait_for` reads it.
fn seconds(limit: f64) -> Duration {
    Duration::try_from_secs_f64(limit.max(0.0)).unwrap_or(Duration::MAX)
}

/// Stored MiOS knowledge that matches `query`, as a prompt block; "" when there is none or it failed.
pub fn rag_enrich<'a>(app: &'a Arc<App>, query: &'a str) -> BoxFuture<'a, String> {
    Box::pin(async move {
        let settings = app.part::<Settings>();
        if !settings.rag_enabled || query.trim().is_empty() {
            return String::new();
        }
        let child = tokio::process::Command::new(&settings.rag_bin)
            .args(["query", py::head(query, 500), "--k"])
            .arg(settings.rag_k.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        let Ok(child) = child else {
            return String::new();
        };
        match tokio::time::timeout(Duration::from_secs(10), child.wait_with_output()).await {
            Ok(Ok(output)) => knowledge_block(&String::from_utf8_lossy(&output.stdout)),
            _ => String::new(),
        }
    })
}

/// The hits `mios-rag` printed, as a prompt block; "" when there are none.
fn knowledge_block(printed: &str) -> String {
    let found = jsonsalvage::loads_lenient(printed).unwrap_or_default();
    let lines: Vec<String> = found["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|hit| py::truthy(&hit["text"]))
        .map(|hit| {
            let source = hit.get("source").map(py::str).unwrap_or_default();
            let text = py::str(&hit["text"]);
            format!("- ({source}) {}", py::head(text.trim(), 320))
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "MiOS knowledge relevant to this request (retrieved; cite/use if helpful, ignore if not):\n{}",
        lines.join("\n")
    )
}

/// The verbs that show the state a plan asks about; none unless it is about this machine.
fn live_state_verbs(plan: &Value, domain: Option<&str>) -> &'static [&'static str] {
    if !py::truthy(&plan["local_state"]) {
        return &[];
    }
    let scope = py::str_or_empty(&plan["state_scope"]).to_lowercase();
    match (scope.trim(), domain) {
        ("inventory", _) => &["mios_apps"],
        (_, Some("apps_windows")) => &["list_windows"],
        ("live", Some("system")) => {
            let hints = plan["hint_tools"].as_array();
            if hints.is_some_and(|hints| hints.iter().any(|hint| hint == "service_status")) {
                &[]
            } else {
                &["system_status", "container_status"]
            }
        }
        ("live", _) => &[
            "list_windows",
            "process_list",
            "container_status",
            "system_status",
        ],
        (_, Some("system")) => &["system_status"],
        _ => &[
            "system_status",
            "mios_apps",
            "process_list",
            "container_status",
            "list_windows",
        ],
    }
}

/// The read-only calls a plan leads to, in order: `core` first, then its hints. A hinted verb is left out when it
/// needs an argument the plan does not give.
fn read_tool_calls(
    verbs: &Value,
    plan: &Value,
    core: &[&str],
    web_verbs: &[&str],
) -> Vec<(String, Value)> {
    let hints = plan["hint_tools"].as_array().into_iter().flatten();
    let hints = hints
        .map(|hint| py::str(hint).trim().to_owned())
        .filter(|hint| !core.contains(&hint.as_str()));
    let names = core.iter().map(|verb| (*verb).to_owned()).chain(hints);
    let argument = |key: &str| py::str_or_empty(&plan[key]).trim().to_owned();
    let filter = argument("inventory_filter");
    names
        .filter(|tool| !web_verbs.contains(&tool.as_str()))
        .filter_map(|tool| {
            let row = verbs.get(&tool).filter(|row| row["permission"] == "read")?;
            let args = match tool.as_str() {
                "mios_apps" if !filter.is_empty() => json!({"filter": filter}),
                "service_status" if py::truthy(&plan["_target_service"]) => {
                    json!({"name": argument("_target_service")})
                }
                _ => json!({}),
            };
            let mut params = row["params"].as_object().into_iter().flatten();
            let lacks_one = params.any(|(name, spec)| {
                spec.is_object() && spec.get("default").is_none() && args.get(name).is_none()
            });
            (core.contains(&tool.as_str()) || !lacks_one).then_some((tool, args))
        })
        .collect()
}

/// Runs the read-only verbs the plan hints at and returns their output as a prompt block; "" when none ran.
/// Never runs a verb that writes. Adds each verb it ran to the plan's `_readtool_steps`.
pub fn read_tool_enrich<'a>(
    app: &'a Arc<App>,
    refined: Option<&'a mut Value>,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, String> {
    Box::pin(async move {
        let settings = app.part::<Settings>();
        let Some(plan) =
            refined.filter(|plan| settings.read_tool_enrich_enabled && py::truthy(plan))
        else {
            return String::new();
        };
        let core = live_state_verbs(plan, routed_domain().as_deref());
        let mut most = usize::try_from(settings.read_tool_enrich_max).unwrap_or(0);
        if py::truthy(&plan["local_state"]) {
            most = most.max(core.len() + 1);
        }
        let calls = read_tool_calls(
            &app.part::<VerbCatalog>().verbs,
            plan,
            core,
            settings.web_enrich_verbs,
        );
        let mut ran: Vec<(String, String)> = Vec::new();
        for (tool, args) in calls {
            let has_run = |name: &str| ran.iter().any(|(tool, _)| tool == name);
            if has_run(&tool) || tool == "system_status" && has_run("service_status") {
                continue;
            }
            if ran.len() >= most {
                break;
            }
            let call = dispatch::dispatch_mios_verb(app, &tool, &args, session_id);
            let limit = seconds(settings.read_tool_enrich_timeout);
            let Ok(Ok(result)) = tokio::time::timeout(limit, call).await else {
                continue;
            };
            let text = match &result {
                Value::Array(_) | Value::Object(_) => py::dumps_utf8(&result),
                other => py::str(other),
            };
            let text = text.trim();
            if ["", "{}", "null", "\"\"", "[]"].contains(&text) {
                continue;
            }
            let step = json!({"emoji": "\u{1f527}", "label": "tool", "detail": tool});
            if let Some(plan) = plan.as_object_mut() {
                let steps = plan.entry("_readtool_steps").or_insert_with(|| json!([]));
                if let Some(steps) = steps.as_array_mut() {
                    steps.push(step);
                }
            }
            let shown = toolexec::cap_verb_result(app, &tool, text);
            ran.push((tool, shown));
        }
        if ran.is_empty() {
            return String::new();
        }
        let names: Vec<String> = ran.iter().map(|(tool, _)| py::repr_str(tool)).collect();
        crate::info!("read-tool enrich: ran [{}]", names.join(", "));
        let blocks: Vec<String> = ran
            .iter()
            .map(|(tool, out)| format!("### {tool}\n{out}"))
            .collect();
        format!(
            "LIVE MiOS STATE -- the pipeline ran these READ-only tools for this turn; GROUND your answer on the \
             real output below. CITE it; report ONLY what is shown; NEVER invent system state. If a block ends with \
             \u{27ea}\u{2026} OUTPUT TRUNCATED \u{2026}\u{27eb} the list is INCOMPLETE -- say it continues \
             ('\u{2026}and more not shown') and do NOT fabricate the omitted entries, PIDs, names, or counts:\n\n{}",
            blocks.join("\n\n")
        )
    })
}

/// True when any verb of this routing domain writes.
pub fn is_action_domain(app: &Arc<App>, domain: Option<&str>) -> bool {
    let Some(domain) = domain.filter(|domain| !domain.is_empty()) else {
        return false;
    };
    let routing = app.part::<RoutingDomains>();
    let catalog = app.part::<VerbCatalog>();
    let verbs = routing.domains[domain]["verbs"].as_array();
    verbs.into_iter().flatten().any(|verb| {
        let row = catalog.verbs.get(py::str(verb));
        row.is_some_and(|row| py::str(&row["permission"]).to_lowercase() == "write")
    })
}

const COMPUTE_JUDGE: &str = "Decide, by MEANING not keywords: to fully and CORRECTLY answer the user, is a \
non-trivial CALCULATION required that a language model cannot do reliably in its head -- e.g. multi-digit or \
exact arithmetic, statistics, unit/currency conversion, counting, or a date/time difference? Examples: 'what is \
19387*4472', 'split an $80 bill three ways', 'how many days until Nov 3', 'how old is someone born in 1991' -> \
true. 'what is the capital of France', 'summarize this article', 'what is 2+2' (trivial) -> false.";

/// Asks the router model whether the answer needs a real calculation; false when it cannot tell.
/// Traced as the "route" stage.
pub fn needs_compute<'a>(app: &'a Arc<App>, user_text: &'a str) -> BoxFuture<'a, bool> {
    traced_stage(
        app,
        "route",
        Box::pin(async move {
            if user_text.trim().is_empty() {
                return false;
            }
            let config = app.part::<Config>();
            let body = json!({
                "model": config.router_model,
                "messages": [
                    {"role": "system", "content": COMPUTE_JUDGE},
                    {"role": "user", "content": py::head(user_text, 2000)},
                ],
                "response_format": {"type": "json_schema", "json_schema": {
                    "name": "compute", "strict": true, "schema": {
                        "type": "object",
                        "properties": {"needs_compute": {"type": "boolean"}},
                        "required": ["needs_compute"], "additionalProperties": false}}},
                "chat_template_kwargs": {"enable_thinking": false},
                "temperature": 0.0, "max_tokens": 30, "stream": false,
            });
            let url = format!("{}/v1/chat/completions", config.planner_endpoint);
            let limit = config.planner_timeout_s as f64;
            let Ok(reply) = outbound::post_json(app, &url, &body, Vec::new(), limit).await else {
                return false;
            };
            if reply.status != 200 {
                return false;
            }
            let reply = reply.json().await.unwrap_or_default();
            reply["choices"][0]["message"]["content"]
                .as_str()
                .and_then(jsonsalvage::loads_lenient)
                .is_some_and(|verdict| verdict["needs_compute"] == true)
        }),
    )
}

/// `_CAP_SKILLS_CACHE`
struct CapSkills(OnceLock<Arc<Value>>);

impl Part for CapSkills {
    fn build(_: &App) -> Self {
        CapSkills(OnceLock::new())
    }
}

/// The JSON skills shipped with the system, `{name: spec}`, read once; `{}` when unreadable.
pub fn cap_skills(app: &Arc<App>) -> Arc<Value> {
    let read = || capreg::load_skills_from_dir(app, &app.part::<Settings>().cap_skills_dir);
    let held = app.part::<CapSkills>();
    held.0.get_or_init(|| Arc::new(read())).clone()
}

/// `_KERNEL`'s "dag" handler: runs the plan's named workflow when `[orchestration].conductor_enable` is on
/// and it has one, else the plan as a DAG. A null `refined` is an empty plan.
pub fn kernel_dag_handler<'a>(
    app: &'a Arc<App>,
    refined: &'a mut Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        let switch = &toml_section(app, "orchestration")["conductor_enable"];
        let conductor =
            ["true", "1", "yes", "on"].contains(&py::str(switch).to_lowercase().as_str());
        if let Some(workflow) = refined.get("workflow").filter(|_| conductor) {
            let params = &refined["params"];
            return conductor::execute_conductor_workflow(
                app,
                &py::str(workflow),
                params,
                session_id,
            )
            .await;
        }
        if refined.is_null() {
            *refined = json!({});
        }
        dag_exec::execute_dag(app, refined, session_id).await
    })
}

/// `{enforced, offline, external_endpoints, checks}`: which configured model endpoints are outside the
/// operator's own network.
pub fn offline_posture(app: &Arc<App>) -> Value {
    let check = |role: &str, url: &str| json!({"role": role, "endpoint": url, "local": is_local_endpoint(url)});
    let config = app.part::<Config>();
    let settings = app.part::<Settings>();
    let mut checks = vec![
        check("refine", &config.refine_endpoint),
        check("polish", &config.polish_endpoint),
        check("router", &config.router_endpoint),
        check("planner", &config.planner_endpoint),
        check("micro", &config.micro_endpoint),
        check("verb_embed", &settings.verb_embed_url),
    ];
    for (name, cfg) in app.part::<AgentRegistry>().all().iter() {
        let endpoint = py::str_or_empty(&cfg["endpoint"]);
        checks.push(check(&format!("agent:{name}"), &endpoint));
        let cpu = py::str_or_empty(&cfg["cpu_endpoint"]);
        if !cpu.is_empty() {
            checks.push(check(&format!("agent:{name}.cpu"), &cpu));
        }
    }
    let external: Vec<&Value> = checks.iter().filter(|row| row["local"] == false).collect();
    json!({
        "enforced": settings.offline_enforce,
        "offline": external.is_empty(),
        "external_endpoints": external,
        "checks": checks,
    })
}

/// Failed embeddings: when one was last logged, and how many have not been since.
#[derive(Default)]
struct EmbedFailures(Mutex<(f64, u64)>);

impl Part for EmbedFailures {
    fn build(_: &App) -> Self {
        EmbedFailures::default()
    }
}

impl EmbedFailures {
    /// The line to log for this failure, at most one for each `interval` seconds.
    fn note(&self, why: &str, interval: f64, now: f64) -> Option<String> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if now - held.0 < interval {
            held.1 += 1;
            return None;
        }
        let (_, suppressed) = std::mem::replace(&mut *held, (now, 0));
        Some(if suppressed == 0 {
            format!("embed call failed: {why}")
        } else {
            format!(
                "embed call failed: {why} (+{suppressed} more suppressed in last {interval:.0}s)"
            )
        })
    }
}

/// Send one embedding request. A reply without a vector is None; Err is worth a log line.
async fn request_embedding(
    app: &Arc<App>,
    text: &str,
    caller: &str,
    background: bool,
) -> Result<Option<Vec<f64>>, String> {
    let settings = app.part::<Settings>();
    let body = json!({"model": settings.verb_embed_model, "input": text});
    let request = http::post(&settings.verb_embed_url, &body)
        .body(py::dumps(&body))
        .timeout(httpclient::DEFAULT_TIMEOUT);
    let reply = {
        let _slot = embedgate::embed_slot(app, caller, background, 1).await;
        let reply = httpclient::post(app, request)
            .await
            .map_err(|e| e.to_string())?;
        let status = reply.status;
        let bytes = reply.bytes().await.map_err(|e| e.to_string())?;
        if status != 200 {
            return Ok(None);
        }
        bytes
    };
    let reply: Value = serde_json::from_slice(&reply).map_err(|e| e.to_string())?;
    let malformed = || "the reply is not an embedding".to_owned();
    if !reply.is_object() {
        return Err(malformed());
    }
    let Some(first) = reply["data"].as_array().and_then(|rows| rows.first()) else {
        return Ok(None);
    };
    if !first.is_object() {
        return Err(malformed());
    }
    let Some(vector) = first["embedding"].as_array().filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let vector: Option<Vec<f64>> = vector.iter().map(py::float).collect();
    vector.map(Some).ok_or_else(malformed)
}

/// The embedding of one text; None when it is blank or the lane failed. `prefix` is put before a text that
/// lacks it. `caller` names the calling function in the log of slow requests; a `background` caller lets
/// live chat go first.
pub fn embed_one<'a>(
    app: &'a Arc<App>,
    text: &'a str,
    prefix: Option<&'a str>,
    caller: &'a str,
    background: bool,
) -> BoxFuture<'a, Option<Vec<f64>>> {
    Box::pin(async move {
        if text.trim().is_empty() {
            return None;
        }
        let prefix = prefix.filter(|prefix| !text.starts_with(prefix));
        let text = format!("{}{text}", prefix.unwrap_or_default());
        match request_embedding(app, &text, caller, background).await {
            Ok(vector) => vector,
            Err(why) => {
                let interval = app.part::<Settings>().embed_fail_log_interval;
                let line = app.part::<EmbedFailures>().note(&why, interval, py::now());
                if let Some(line) = line {
                    crate::warning!("{line}");
                }
                None
            }
        }
    })
}

/// URL and body of an unstreamed chat completion. `endpoint` may end in `/v1` or not.
pub fn polish_post(
    endpoint: &str,
    model: &str,
    messages: &Value,
    max_tokens: i64,
    temperature: f64,
) -> (String, Value) {
    let base = endpoint.trim_end_matches('/');
    let base = base.strip_suffix("/v1").unwrap_or(base);
    let body = json!({
        "model": model, "messages": messages, "stream": false,
        "max_tokens": max_tokens, "temperature": temperature,
    });
    (format!("{base}/v1/chat/completions"), body)
}

/// The catalog's visible read-only verbs as OpenAI tools, for council lanes. The caller checks
/// `[dispatch].council_tools`.
pub fn council_read_tools(app: &Arc<App>) -> Vec<Value> {
    let catalog = app.part::<VerbCatalog>();
    let reads: Map<String, Value> = catalog
        .verbs
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, row)| row["permission"] == "read" && !py::truthy(&row["hidden"]))
        .map(|(verb, row)| (verb.clone(), row.clone()))
        .collect();
    let none = HashSet::new();
    toolcatalogue::catalogue_tools(app, &Value::Object(reads), None, &none, &none)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::grounding::ClientEnv,
        routing::chat::tests::{script, Host, Says},
        transport::mcp_gateway::put_test_tool,
    };
    use axum::{extract::State, routing::post, Json, Router};

    /// A model lane that answers every POST with `reply` and keeps the texts it got.
    async fn lane(status: u16, reply: Value) -> (String, Arc<Mutex<Vec<String>>>) {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let status = axum::http::StatusCode::from_u16(status).unwrap();
        let keep = move |State(seen): State<Arc<Mutex<Vec<String>>>>, body: String| async move {
            seen.lock().unwrap().push(body);
            (status, Json(reply))
        };
        let routes = Router::new().fallback(post(keep)).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await });
        (url, seen)
    }

    #[test]
    fn settings_hosts_and_plans_are_read_as_the_python_reads_them() {
        let label = "a".repeat(64);
        for (value, hosts) in [
            (
                json!(["localhost", "127.0.0.1", "::1", "MiOS-Hermes"]),
                "127.0.0.1 ::1 localhost mios-hermes",
            ),
            (
                json!("Localhost, mios-hermes,, a.example."),
                "a.example. localhost mios-hermes",
            ),
            (
                json!("mios-hermes, , explicit-override.example,"),
                "explicit-override.example mios-hermes",
            ),
            (json!("fe80::1%eth0"), "fe80::1%eth0"),
            (json!("1.2.3"), "1.2.3"),
            (json!("a.b"), "a.b"),
            // One malformed entry, and no host is trusted.
            (json!(null), ""),
            (json!({}), ""),
            (json!([]), ""),
            (json!(["localhost", 7]), ""),
            (json!(["localhost", ""]), ""),
            (json!(["localhost", "https://outside.example"]), ""),
            (json!("localhost, a@b"), ""),
            (json!("1.2.3.400"), ""),
            (json!("1.2.3.4."), ""),
            (json!("fe80::1%"), ""),
            (json!("[::1]"), ""),
            (json!("host:80"), ""),
            (json!("bad host"), ""),
            (json!("x..y"), ""),
            (json!("a_b"), ""),
            (json!("-invalid"), ""),
            (json!([label]), ""),
        ] {
            let got: Vec<_> = parse_allowlist_hosts(&value).into_iter().collect();
            assert_eq!(got.join(" "), hosts, "{value}");
        }
        for (set, hosts) in [
            (None, "vendor"),
            (Some(" mine, other "), "mine other"),
            // A malformed override does not fall back to the shipped list.
            (Some("mine, a/b"), ""),
        ] {
            let toml = "[security]\nallowlist_hosts = ['vendor']";
            let env = set.map(|hosts| ("MIOS_SECURITY_ALLOWLIST_HOSTS", hosts));
            let app = App::for_test(toml, &env.into_iter().collect::<Vec<_>>());
            let got: Vec<_> = app
                .part::<AllowlistHosts>()
                .0
                .iter()
                .map(|host| host.to_owned())
                .collect();
            assert_eq!(got.join(" "), hosts, "{set:?}");
        }

        for (url, remote, local) in [
            ("", false, true),
            ("http://localhost:8500/v1", false, true),
            ("http://[::1]:80", false, true),
            ("http://[::1]", true, false),
            ("0.0.0.0:1", false, true),
            ("10.0.0.4", true, true),
            ("http://node.tail.ts.net:1", true, true),
            ("https://HOST", true, true),
            ("u@localhost:3", true, true),
            ("http://172.31.0.1:1", true, true),
            ("http://172.32.0.1", true, false),
            ("https://api.example.com/v1", true, false),
            ("http://100.64.0.1", true, true),
            ("http://100.128.0.1", true, false),
            ("http://user:pw@10.1.1.1:8/", true, true),
            ("8.8.8.8", true, false),
            ("127.9.9.9", true, true),
        ] {
            let got = (is_remote_endpoint(url), is_local_endpoint(url));
            assert_eq!(got, (remote, local), "{url}");
        }
        for (agent, probed) in [
            (json!({"health_gate": true}), true),
            (json!({"endpoint": "http://localhost:1"}), false),
        ] {
            assert_eq!(should_health_probe(&agent), probed, "{agent}");
        }
        let env = [
            ("MIOS_REFINE_ENDPOINT", "https://api.example.com"),
            ("MIOS_OFFLINE_ENFORCE", "no"),
        ];
        let app = App::for_test("", &env);
        app.part::<AgentRegistry>().insert(
            "far",
            json!({"endpoint": "http://10.0.0.2:1/v1", "cpu_endpoint": "http://8.8.8.8/v1"}),
        );
        let posture = offline_posture(&app);
        assert_eq!(posture["enforced"], false);
        assert_eq!(posture["offline"], false);
        assert_eq!(
            posture["external_endpoints"],
            json!([
                {"role": "refine", "endpoint": "https://api.example.com", "local": false},
                {"role": "agent:far.cpu", "endpoint": "http://8.8.8.8/v1", "local": false},
            ])
        );
        let far = json!({"role": "agent:far", "endpoint": "http://10.0.0.2:1/v1", "local": true});
        assert!(posture["checks"].as_array().unwrap().contains(&far));

        // The verbs a plan needs to know the state of the machine.
        let mut verbs = json!({
            "mios_apps": {"permission": "read", "params": {"filter": {"type": "string"}}},
            "service_status": {"permission": "read",
                "params": {"name": {"type": "string"}, "n": {"default": 5}}},
            "open_app": {"permission": "write"},
            "read_file": {"permission": "read", "params": {"path": {}}},
        });
        for verb in [
            "list_windows",
            "system_status",
            "container_status",
            "process_list",
            "web_search",
            "service_list",
        ] {
            verbs[verb] = json!({"permission": "read"});
        }
        let state = |scope: &str| json!({"local_state": true, "state_scope": scope});
        for (plan, domain, expected) in [
            (
                json!({"hint_tools": ["open_app", "web_search", "read_file", "service_list", "mios_apps"]}),
                Some("system"),
                "service_list",
            ),
            (
                json!({"hint_tools": ["mios_apps", "service_status"],
                    "inventory_filter": " steam ", "_target_service": "sshd "}),
                None,
                r#"mios_apps{"filter":"steam"} service_status{"name":"sshd"}"#,
            ),
            (
                state("live"),
                None,
                "list_windows process_list container_status system_status",
            ),
            (
                state("Live "),
                Some("system"),
                "system_status container_status",
            ),
            (state("live"), Some("apps_windows"), "list_windows"),
            (state("inventory"), Some("system"), "mios_apps"),
            (
                state(""),
                None,
                "system_status mios_apps process_list container_status list_windows",
            ),
            (state(""), Some("system"), "system_status"),
            (state(""), Some("apps_windows"), "list_windows"),
            (
                json!({"local_state": true, "state_scope": "live",
                    "hint_tools": ["service_status", "system_status"], "_target_service": "sshd"}),
                Some("system"),
                r#"service_status{"name":"sshd"} system_status"#,
            ),
            // A state verb that is also hinted is asked for once, even when it fails.
            (
                json!({"local_state": true, "state_scope": "inventory",
                    "hint_tools": ["mios_apps", "service_list"]}),
                None,
                "mios_apps service_list",
            ),
        ] {
            let core = live_state_verbs(&plan, domain);
            let calls: Vec<_> = read_tool_calls(&verbs, &plan, core, &["web_search"])
                .iter()
                .map(|(tool, args)| format!("{tool}{args}").replace("{}", ""))
                .collect();
            assert_eq!(calls.join(" "), expected, "{plan} {domain:?}");
        }

        let failures = EmbedFailures::default();
        for (at, logged) in [
            (100.0, Some("embed call failed: down")),
            (101.0, None),
            (159.0, None),
            (
                160.0,
                Some("embed call failed: down (+2 more suppressed in last 60s)"),
            ),
            (220.0, Some("embed call failed: down")),
        ] {
            assert_eq!(failures.note("down", 60.0, at).as_deref(), logged, "{at}");
        }
        for base in ["http://h:1/v1/", "http://h:1"] {
            let (url, body) = polish_post(base, "m", &json!([]), 5, 0.0);
            assert_eq!(url, "http://h:1/v1/chat/completions", "{base}");
            assert_eq!(
                py::dumps(&body),
                r#"{"model": "m", "messages": [], "stream": false, "max_tokens": 5, "temperature": 0.0}"#,
                "{base}"
            );
        }
    }

    /// Every writer of a tainting call puts its row in the conversation, for both stores.
    async fn taint_rows() {
        let host = Host::start(Says::default()).await;
        let toml = "[security]\nprovenance_taint = true\ntaint_verbs = ['fetch_page']\n\
            [verbs.fetch_page]\nsection = 'Web'\npermission = 'read'\ncmd = 'fetch {url!}'";
        let app = host.app(toml, &[]);
        put_test_tool(&app, "mcp.web.open", json!({"taint": "untrusted_web"}));
        for (tool, session, linked) in [
            ("mcp.web.open", "openwebui:chat-7", true),
            ("mcp.web.open", "chat-1; REMOVE TABLE tool_call", false),
            ("fetch_page", "chat-2", true),
        ] {
            host.stored.lock().unwrap().clear();
            let args = json!({"url": "https://x.test"});
            let work = async {
                if tool == "fetch_page" {
                    let mut plan = json!({"nodes": [{"id": "n1", "tool": tool, "args": args}]});
                    kernel_dag_handler(&app, &mut plan, Some(session)).await;
                    return;
                }
                ctx::set(toolexec::OrchCtx {
                    refined: None,
                    chat_id: String::new(),
                    model: String::new(),
                    session_id: Some(session.into()),
                    last_user_text: String::new(),
                    persona_system: String::new(),
                });
                let call = json!({"id": "c", "type": "function",
                    "function": {"name": tool, "arguments": args.to_string()}});
                toolexec::exec_tool_calls(&app, &[call], &|_| {}, true).await;
            };
            ctx::scope(work).await;
            let written = || {
                let rows = host.stored.lock().unwrap();
                let quoted = format!("tool = \"{tool}\"");
                let mut rows = rows
                    .iter()
                    .filter(|sql| sql.contains("; CREATE tool_call ") && sql.contains(&quoted));
                rows.next_back().cloned()
            };
            let mut row = written();
            for _ in 0..400 {
                if row.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
                row = written();
            }
            let label = format!("{tool} in {session}");
            let row = row.unwrap_or_else(|| panic!("{label}: {:?}", host.stored.lock().unwrap()));
            assert!(row.contains("tainted = true"), "{label}: {row}");
            assert!(
                row.contains(&format!("session_id = \"{session}\"")),
                "{label}: {row}"
            );
            // An id that is no conversation key is a value and never a part of the statement.
            let link = format!(", session = {session};");
            assert_eq!(row.ends_with(&link), linked, "{label}: {row}");
            assert_eq!(row.contains(", session = "), linked, "{label}: {row}");
        }
    }

    #[tokio::test]
    async fn a_turn_keeps_its_depth_tenant_spans_and_sources() {
        taint_rows().await;

        // Spans end with their work and give the parent back.
        let app = App::for_test("", &[]);
        ctx::scope(async {
            drop(trace_span(&app, "untraced", Map::new()));
            ctx::set(TraceId("t".into()));
            let outer = trace_span(&app, "outer", Map::new());
            let parent = ctx::get::<SpanId>().unwrap();
            let done = traced_stage(&app, "stage", Box::pin(async { 7 }));
            assert_eq!(done.await, 7);
            let stuck = traced_stage(&app, "stuck", Box::pin(std::future::pending::<()>()));
            let stuck = tokio::time::timeout(Duration::from_millis(5), stuck);
            assert!(stuck.await.is_err());
            assert_eq!(ctx::get::<SpanId>(), Some(parent.clone()));
            outer.fail("ValueError");
            assert_eq!(ctx::get::<SpanId>(), None);
            let spans = app.part::<Tracer>().get_trace("t");
            let got: Vec<_> = spans
                .iter()
                .map(|s| (&*s.name, &*s.status, &*s.error, &*s.parent_id))
                .collect();
            assert_eq!(
                got,
                [
                    ("stage", "ok", "", &*parent.0),
                    ("stuck", "error", "CancelledError", &*parent.0),
                    ("outer", "error", "ValueError", ""),
                ]
            );
        })
        .await;

        // The depth crosses requests, and a loop ends the fan-out.
        let toml = "[dispatch]\nmax_dispatch_depth = 2\n[a2a]\nself_id = 'Me'";
        let app = App::for_test(toml, &[]);
        ctx::scope(async {
            seed_hop_from_headers(&app, Some("1"), Some(" other "));
            assert!(!depth_exhausted(&app));
            let sent = [(HOP_HEADER, "2"), (VIA_HEADER, "other,me")];
            let sent = sent.map(|(name, value)| (name.to_owned(), value.to_owned()));
            assert_eq!(hop_via_headers(&app), sent);
            assert_eq!(enter_dispatch_hop(), 2);
            assert!(depth_exhausted(&app));
        })
        .await;
        ctx::scope(async {
            seed_hop_from_headers(&app, Some(" "), Some("other, ME"));
            assert_eq!(dispatch_depth(), 2);
            assert!(depth_exhausted(&app));
        })
        .await;

        // The tenant is the name, else the address.
        ctx::scope(async {
            assert_eq!(turn_tenant(), None);
            for (env, tenant) in [
                (
                    json!({"user_name": " ann ", "user_email": "a@x"}),
                    Some("ann"),
                ),
                (json!({"user_name": "", "user_email": "a@x"}), Some("a@x")),
                (json!({"user_name": " ", "user_email": "a@x"}), None),
                (json!([]), None),
            ] {
                ctx::set(ClientEnv(env.clone()));
                assert_eq!(turn_tenant().as_deref(), tenant, "{env}");
            }
        })
        .await;

        // Stored knowledge comes from the helper.
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("rag");
        let text = r#"#!/bin/sh
printf '%s|' "$@" > "$0.args"
echo '{"hits":[{"source":"a.md","text":"  one "},{"text":"two"},{"source":null,"text":3},"x",{"source":"n","text":""}]}'
"#;
        script(&bin, text).await;
        let bin = bin.to_str().unwrap();
        for (bin, question, found, args) in [
            (
                bin,
                "how \u{e9}",
                "MiOS knowledge relevant to this request (retrieved; cite/use if helpful, ignore if not):\n\
                 - (a.md) one\n- () two\n- (None) 3",
                "query|how \u{e9}|--k|4|",
            ),
            (bin, " ", "", "query|how \u{e9}|--k|4|"),
            ("/nonexistent/rag", "q", "", "query|how \u{e9}|--k|4|"),
        ] {
            let app = App::for_test("", &[("MIOS_RAG_BIN", bin)]);
            assert_eq!(rag_enrich(&app, question).await, found, "{bin} {question}");
            let asked = std::fs::read_to_string(dir.path().join("rag.args")).unwrap();
            assert_eq!(asked, args, "{bin} {question}");
        }
        assert_eq!(knowledge_block("no such table"), "");

        // A calculation is needed only when the model says true.
        for (status, content, needed) in [
            (200, "{\"needs_compute\": true}", true),
            (200, "{\"needs_compute\": \"true\"}", false),
            (200, "yes", false),
            (500, "{\"needs_compute\": true}", false),
        ] {
            let reply = json!({"choices": [{"message": {"content": content}}]});
            let (url, seen) = lane(status, reply).await;
            let env = [("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", url.as_str())];
            let app = App::for_test("", &env);
            assert_eq!(
                needs_compute(&app, "19387*4472").await,
                needed,
                "{status} {content}"
            );
            assert!(!needs_compute(&app, " ").await, "{status} {content}");
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1, "{status} {content}");
            let asked: Value = serde_json::from_str(&seen[0]).unwrap();
            assert_eq!(
                asked["messages"][1]["content"], "19387*4472",
                "{status} {content}"
            );
        }

        // One text becomes one vector, asked for in Python's own spelling of JSON.
        let good = json!({"data": [{"embedding": [1, 0.5]}]});
        let whole = json!({"data": [{"embedding": [1]}]});
        let asked = Some(SEARCH_QUERY);
        let vector = Some(vec![1.0, 0.5]);
        for (status, reply, text, prefix, got, sent) in [
            (
                200,
                good.clone(),
                "a",
                asked,
                vector.clone(),
                r#"{"model": "e", "input": "search_query: a"}"#,
            ),
            (
                200,
                good.clone(),
                "search_query: b",
                asked,
                vector.clone(),
                r#"{"model": "e", "input": "search_query: b"}"#,
            ),
            (
                200,
                good.clone(),
                "c",
                None,
                vector,
                r#"{"model": "e", "input": "c"}"#,
            ),
            (
                200,
                whole.clone(),
                "\u{e9}",
                None,
                Some(vec![1.0]),
                r#"{"model": "e", "input": "\u00e9"}"#,
            ),
            (200, good, " ", asked, None, ""),
            (
                200,
                json!({"data": []}),
                "a",
                asked,
                None,
                r#"{"model": "e", "input": "search_query: a"}"#,
            ),
            (
                200,
                json!({"data": [{"embedding": []}]}),
                "a",
                asked,
                None,
                r#"{"model": "e", "input": "search_query: a"}"#,
            ),
            (
                200,
                json!({"data": [{"embedding": ["x"]}]}),
                "a",
                asked,
                None,
                r#"{"model": "e", "input": "search_query: a"}"#,
            ),
            (
                200,
                json!([]),
                "a",
                asked,
                None,
                r#"{"model": "e", "input": "search_query: a"}"#,
            ),
            (
                503,
                whole,
                "a",
                asked,
                None,
                r#"{"model": "e", "input": "search_query: a"}"#,
            ),
        ] {
            let label = format!("{status} {reply} {text}");
            let (url, seen) = lane(status, reply).await;
            let env = [
                ("MIOS_VERB_EMBED_URL", url.as_str()),
                ("MIOS_AI_EMBED_MODEL", "e"),
            ];
            let app = App::for_test("", &env);
            assert_eq!(
                embed_one(&app, text, prefix, "t", false).await,
                got,
                "{label}"
            );
            assert_eq!(seen.lock().unwrap().join(" "), sent, "{label}");
        }
    }
}
