// AI-hint: Council guards: prompts with today's date, identity and stale-year scrubbing, blocking of repeated failed tool calls, and per-question findings.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/fanout_guards.py, src/mios-rs/mios-agent-pipe/src/routing/fanout.rs
use crate::app::{App, Part};
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

/// What the server found out about one question; the outer None means not looked up yet.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuestionFacts {
    pub domain: Option<Option<String>>,
    /// Web findings, empty when there were none.
    pub web: Option<String>,
}

/// Shared by every request about the same question. Do not hold the lock across an await.
pub type SharedFacts = Arc<Mutex<QuestionFacts>>;

/// The most recently used questions by key, oldest first.
pub struct Questions(Mutex<VecDeque<([u8; 32], SharedFacts)>>);

impl Part for Questions {
    fn build(_app: &App) -> Self {
        Questions(Mutex::default())
    }
}

/// The findings for this question in this conversation, for this person and place (`who` is the client environment).
/// Empty when the last message is the user's; kept while tool calls send the question again.
pub fn tc_question_facts(
    app: &Arc<App>,
    messages: &Value,
    conversation: Option<&str>,
    text: &str,
    who: Option<&Value>,
) -> SharedFacts {
    todo!("port")
}

pub fn tc_system_prompt(followup: bool) -> String {
    todo!("port")
}

pub fn tc_sanitize_identity(text: &str) -> String {
    todo!("port")
}

pub fn tc_extract_user_texts(messages: &Value) -> Vec<String> {
    todo!("port")
}

/// (tool name, normalized arguments) of the calls whose last outcome this turn was a failure, sorted.
pub fn tc_failed_records(messages: &Value) -> Vec<(String, String)> {
    todo!("port")
}

/// The request itself, or its tool-free final form once too many calls in a row have failed.
pub fn tc_budget_failed_tools(app: &Arc<App>, body: &Value) -> Value {
    todo!("port")
}

/// The calls that may go out, and whether any was blocked.
pub fn tc_filter_calls(calls: &[Value], body: &Value) -> (Vec<Value>, bool) {
    todo!("port")
}

/// The request without tools, told to answer from what is already known.
pub fn tc_final_request(body: &Value) -> Value {
    todo!("port")
}

pub fn tc_failed_calls_advisory(messages: &Value) -> Option<String> {
    todo!("port")
}

/// Corrects invented past years in web searches and drops malformed labels.
pub fn tc_rewrite_tool_args(fn_name: &str, raw_args: &str, user_texts: &[String]) -> String {
    todo!("port")
}

/// The last three messages, shortened.
pub fn tc_history(messages: &Value) -> Vec<Value> {
    todo!("port")
}

/// The user's request and the latest tool results as one message; empty when no tool has run.
pub fn tc_followup_history(messages: &Value) -> Vec<Value> {
    todo!("port")
}

pub fn tc_advise(body: &Value) -> Value {
    todo!("port")
}

pub fn tc_is_first_leg(messages: &Value) -> bool {
    todo!("port")
}
