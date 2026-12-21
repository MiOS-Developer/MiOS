// AI-hint: Request helpers shared by the turn's stages: trace spans, the limit on nested dispatches, live and stored context for a prompt, embeddings, endpoint locality and the plan handler for DAGs.
// AI-related: usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/observability/trace.rs, src/mios-rs/mios-agent-pipe/src/routing/hopbudget.rs, src/mios-rs/mios-agent-pipe/src/server/registries.rs
use crate::{
    app::{App, Part},
    ctx, py,
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use std::{collections::BTreeSet, sync::Arc};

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
        todo!("port")
    }
}

/// The request's trace id; "" when untraced.
pub fn current_trace_id() -> String {
    todo!("port")
}

/// An open span, the parent of spans opened while it is held. Dropped without `ok` or `fail` (an early
/// return or a cancelled task) it is recorded as an error. Does nothing when the request is not traced.
#[must_use = "the span ends when this is dropped"]
pub struct OpenSpan {}

impl OpenSpan {
    pub fn ok(self) {
        todo!("port")
    }

    /// `kind` names the error, as the exception's class does in Python; never its text.
    pub fn fail(self, kind: &str) {
        todo!("port")
    }
}

impl Drop for OpenSpan {
    fn drop(&mut self) {
        todo!("port")
    }
}

/// `async with _trace_span(name, **attrs)`: hold the result for as long as the work runs.
pub fn trace_span(app: &Arc<App>, name: &str, attrs: Map<String, Value>) -> OpenSpan {
    todo!("port")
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

/// True for an endpoint on another machine; false for an empty one.
pub fn is_remote_endpoint(ep: &str) -> bool {
    todo!("port")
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
    todo!("port")
}

/// `HOP_HEADER` and `VIA_HEADER` for a request to another agent.
pub fn hop_via_headers(app: &Arc<App>) -> Vec<(String, String)> {
    todo!("port")
}

/// Take over the depth and chain of an incoming request, from its `HOP_HEADER` and `VIA_HEADER`.
/// A chain that already has this agent in it allows no further fan-out.
pub fn seed_hop_from_headers(app: &Arc<App>, hop: Option<&str>, via: Option<&str>) {
    todo!("port")
}

/// The person this request is for, by name, else by e-mail address.
pub fn turn_tenant() -> Option<String> {
    todo!("port")
}

/// Stored MiOS knowledge that matches `query`, as a prompt block; "" when there is none or it failed.
pub fn rag_enrich<'a>(app: &'a Arc<App>, query: &'a str) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// Runs the read-only verbs the plan hints at and returns their output as a prompt block; "" when none ran.
/// Never runs a verb that writes. Adds each verb it ran to the plan's `_readtool_steps`.
pub fn read_tool_enrich<'a>(
    app: &'a Arc<App>,
    refined: Option<&'a mut Value>,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// True when any verb of this routing domain writes.
pub fn is_action_domain(app: &Arc<App>, domain: Option<&str>) -> bool {
    todo!("port")
}

/// Asks the router model whether the answer needs a real calculation; false when it cannot tell.
/// Traced as the "route" stage.
pub fn needs_compute<'a>(app: &'a Arc<App>, user_text: &'a str) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}

/// The JSON skills shipped with the system, `{name: spec}`, read once; `{}` when unreadable.
pub fn cap_skills(app: &Arc<App>) -> Arc<Value> {
    todo!("port")
}

/// `_KERNEL`'s "dag" handler: runs the plan's named workflow when `[orchestration].conductor_enable` is on
/// and it has one, else the plan as a DAG. A null `refined` is an empty plan.
pub fn kernel_dag_handler<'a>(
    app: &'a Arc<App>,
    refined: &'a mut Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

/// `{enforced, offline, external_endpoints, checks}`: which configured model endpoints are outside the
/// operator's own network.
pub fn offline_posture(app: &Arc<App>) -> Value {
    todo!("port")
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
    Box::pin(async move { todo!("port") })
}

/// URL and body of an unstreamed chat completion. `endpoint` may end in `/v1` or not.
pub fn polish_post(
    endpoint: &str,
    model: &str,
    messages: &Value,
    max_tokens: i64,
    temperature: f64,
) -> (String, Value) {
    todo!("port")
}

/// The catalog's visible read-only verbs as OpenAI tools, for council lanes. The caller checks
/// `[dispatch].council_tools`.
pub fn council_read_tools(app: &Arc<App>) -> Vec<Value> {
    todo!("port")
}
