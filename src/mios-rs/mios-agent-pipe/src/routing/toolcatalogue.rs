// AI-hint: The one tool catalogue every AI entry point offers ([ai.tool_catalogue]): its verbs and tool specs, action requests, capability grounding, refusals and the desktop-input approval gate.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py, usr/share/mios/ai/tool-grounding.md, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs, src/mios-rs/mios-agent-pipe/src/dispatch.rs
//! `verb_catalog` is always the verb table, verb key to row. Tools are OpenAI tool specs. `messages` is a request's
//! message list, Null when it has none.
use crate::{app::App, py};
use axum::http::HeaderMap;
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};

/// Verb keys of the categories (None: all) in catalogue order; with a `verb_catalog`, only those it has.
pub fn catalogue_verbs(
    app: &Arc<App>,
    cats: Option<&[String]>,
    verb_catalog: Option<&Value>,
) -> Vec<String> {
    todo!("port")
}

/// The categories' verbs taken in turns, so that a list cut short still has the first tool of each.
pub fn ranked_verbs(app: &Arc<App>, cats: &[String], verb_catalog: &Value) -> Vec<String> {
    todo!("port")
}

/// How many tools a compact lane is offered; 0 when it is not set.
pub fn compact_tool_cap(app: &Arc<App>) -> usize {
    todo!("port")
}

/// Seconds a tool may take: `default`, or longer when its row (`verb`) is in a slow section.
pub fn time_limit(app: &Arc<App>, verb: Option<&Value>, default: f64) -> f64 {
    todo!("port")
}

/// The catalogue's tools of the categories (None: all), without the names and verb keys the caller already supplies.
pub fn catalogue_tools(
    app: &Arc<App>,
    verb_catalog: &Value,
    cats: Option<&[String]>,
    exclude_names: &HashSet<String>,
    exclude_verbs: &HashSet<String>,
) -> Vec<Value> {
    todo!("port")
}

/// The name in a tool spec, nested under `function` or not; "" when it has none.
pub fn tool_name(tool: &Value) -> String {
    let nested = &tool["function"]["name"];
    py::str_or_empty(if py::truthy(nested) {
        nested
    } else {
        &tool["name"]
    })
}

/// `tools`, then the catalogue tools of the categories that it lacks.
pub fn merge_catalogue_tools(
    app: &Arc<App>,
    tools: Vec<Value>,
    cats: &[String],
    verb_catalog: &Value,
) -> Vec<Value> {
    todo!("port")
}

/// The categories a request matches when one of them is an action, else none. A short follow-up without a match of its
/// own takes those of the user message before it.
pub fn action_match(app: &Arc<App>, text: &str, messages: &Value) -> Vec<String> {
    todo!("port")
}

/// The refined plan, changed so that an action request never goes to a chat without tools: it then carries
/// `hint_tools` and `_tool_categories`. Any other request gets `refined` back as it was.
pub fn ensure_action_route(
    app: &Arc<App>,
    refined: Option<Value>,
    text: &str,
    messages: &Value,
    verb_catalog: &Value,
) -> Option<Value> {
    todo!("port")
}

/// The shared capability text with the catalogue in it, "" when the catalogue is off. Without a `verb_catalog` it names
/// verb keys instead of the names models see.
pub fn grounding_text(app: &Arc<App>, verb_catalog: Option<&Value>) -> String {
    todo!("port")
}

/// The first paragraph of `grounding_text` and the tools of the matched categories, for a small prompt.
pub fn compact_grounding(app: &Arc<App>, verb_catalog: &Value, cats: &[String]) -> String {
    todo!("port")
}

/// True for an answer that says it cannot do what it has tools for.
pub fn is_refusal(app: &Arc<App>, text: &str) -> bool {
    todo!("port")
}

/// The system message that sends a model back to its tools after a refusal.
pub fn refusal_correction(tool_names: &[String]) -> String {
    todo!("port")
}

/// Whether this call sends keyboard, mouse or controller input. `args` is an object.
pub fn operates_desktop(app: &Arc<App>, tool: &str, args: &Value) -> bool {
    todo!("port")
}

/// `operates_desktop` while `[computer_use].require_approval` is on.
pub fn approval_required(app: &Arc<App>, tool: &str, args: &Value) -> bool {
    todo!("port")
}

/// What the model is told about a call that waits for approval. An empty `model_name` shows `tool`.
pub fn approval_reason(tool: &str, model_name: &str) -> String {
    let shown = if model_name.is_empty() {
        tool
    } else {
        model_name
    };
    format!(
        "'{shown}' injects keyboard or mouse input into the desktop and \
         [computer_use].require_approval is on, so it needs the operator's OK and was \
         NOT executed. Tell the user which action is waiting; replying yes in this chat \
         runs it (or approve it via /v1/hitl/approve and retry the same call)."
    )
}

/// A failed dispatch result with `mios_unavailable` {reason_code, reason, alternatives} added when its output names a
/// known cause; any other result as it was.
pub fn annotate_unavailable(app: &Arc<App>, result: Value) -> Value {
    todo!("port")
}

/// What the user is told about an unavailable condition, by its code; "" for an unknown one.
pub fn unavailable_text(app: &Arc<App>, code: &str) -> String {
    todo!("port")
}

/// A key that stays the same through a conversation whose client sends no chat id: from its headers, its `user`, or its
/// first user message.
pub fn conversation_key(body: &Value, headers: &HeaderMap) -> Option<String> {
    todo!("port")
}

/// The question about the action this turn proposed and did not run (dispatch's proposal variable), or "".
pub fn pending_approval_note() -> String {
    todo!("port")
}
