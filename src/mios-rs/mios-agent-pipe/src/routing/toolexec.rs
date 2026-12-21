// AI-hint: Runs the tool calls a model asked for (verbs, recipes, skills, MCP tools, code mode, node swarms) with their permission and taint checks, and recovers calls a model wrote as text.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolexec.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec_results.rs, src/mios-rs/mios-agent-pipe/src/routing/codemode.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
//! `tools` is always the request's `tools` list; pass an empty slice when it has none, which allows every known verb name.
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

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

/// Tool calls the model wrote into its answer as text, as OpenAI `tool_calls`; only names it may call.
pub fn rescue_tool_calls(app: &Arc<App>, content: &str, tools: &[Value]) -> Vec<Value> {
    todo!("port")
}

/// Whether the text is a tool request that was never run; quoted and fenced examples do not count.
pub fn unfinished_tool_text(app: &Arc<App>, content: &str, tools: &[Value]) -> bool {
    todo!("port")
}

/// The last tool request written into the reasoning text, or "".
pub fn tool_text_in_reasoning(app: &Arc<App>, reasoning: &str, tools: &[Value]) -> String {
    todo!("port")
}

/// A verb's output shortened to its `max_result_chars`, else to READ_TOOL_ENRICH_CHARS.
pub fn cap_verb_result(app: &Arc<App>, verb: &str, out: &str) -> String {
    todo!("port")
}

/// Run the calls in order. Returns one `role: tool` message for each, and whether any call was attempted (not skipped).
pub fn exec_tool_calls<'a>(
    app: &'a Arc<App>,
    tcs: &'a [Value],
    push: Push<'a>,
    allow_write: bool,
) -> BoxFuture<'a, (Vec<Value>, bool)> {
    Box::pin(async move { todo!("port") })
}
