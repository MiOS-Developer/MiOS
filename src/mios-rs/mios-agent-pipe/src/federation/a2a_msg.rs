// AI-hint: Constants and pure helpers of the agent-to-agent protocol: message parts, tasks and JSON-RPC results and errors.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_msg.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_rpc.rs, src/mios-rs/mios-agent-pipe/src/federation/payload_negotiation.rs
use serde_json::{json, Value};

pub const TS_SUBMITTED: &str = "TASK_STATE_SUBMITTED";
pub const TS_WORKING: &str = "TASK_STATE_WORKING";
pub const TS_COMPLETED: &str = "TASK_STATE_COMPLETED";
pub const TS_FAILED: &str = "TASK_STATE_FAILED";
pub const TS_CANCELED: &str = "TASK_STATE_CANCELED";
pub const TS_REJECTED: &str = "TASK_STATE_REJECTED";
/// The states a task never leaves (a2a.py's `_A2A_TERMINAL`).
pub const A2A_TERMINAL: [&str; 4] = [TS_COMPLETED, TS_FAILED, TS_CANCELED, TS_REJECTED];
pub const ROLE_USER: &str = "ROLE_USER";
pub const ROLE_AGENT: &str = "ROLE_AGENT";
pub const A2A_TEXT_MEDIA_TYPE: &str = "text/plain";
pub const A2A_ERROR_DOMAIN: &str = "a2a-protocol.org";
pub const A2A_ERRINFO_TYPE: &str = "type.googleapis.com/google.rpc.ErrorInfo";
pub const A2A_ERR_TASK_NOT_FOUND: i64 = -32001;
pub const A2A_ERR_TASK_NOT_CANCELABLE: i64 = -32002;
pub const A2A_ERR_UNSUPPORTED_OP: i64 = -32004;
pub const A2A_REASON_TASK_NOT_FOUND: &str = "TASK_NOT_FOUND";
pub const A2A_REASON_TASK_NOT_CANCELABLE: &str = "TASK_NOT_CANCELABLE";
pub const A2A_REASON_UNSUPPORTED_OP: &str = "UNSUPPORTED_OPERATION";
pub const A2A_REASON_INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";

pub fn a2a_text_part(text: &str) -> Value {
    json!({"text": text, "mediaType": A2A_TEXT_MEDIA_TYPE})
}

/// The part that carries a reply: a result frame when `reply_format` is the semantic frame, else text.
pub fn a2a_reply_part(text: &str, reply_format: &str, ok: bool) -> Value {
    todo!("port")
}

/// The current UTC time in ISO 8601, with microseconds and a `+00:00` offset.
pub fn a2a_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

/// The text of a message's parts, joined by newlines. `frames` is `A2a::payload_semantic_frame`;
/// without it a semantic frame counts as no text.
pub fn a2a_text_from_message(msg: &Value, frames: bool) -> String {
    todo!("port")
}

/// The first request frame a message carries; always None without `frames`.
pub fn a2a_request_frame(msg: &Value, frames: bool) -> Option<&Value> {
    todo!("port")
}

/// The payload format to answer a SendMessage request in.
pub fn a2a_reply_format(params: &Value, frames: bool) -> &'static str {
    todo!("port")
}

/// A new submitted task holding the message, in the message's own context or a new one.
pub fn a2a_make_task(in_msg: &Value) -> Value {
    todo!("port")
}

pub fn a2a_rpc_ok(mid: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": mid, "result": result})
}

/// A JSON-RPC error; `reason` attaches a typed detail, which carries `metadata` when that is not empty.
pub fn a2a_rpc_err(
    mid: &Value,
    code: i64,
    message: &str,
    reason: Option<&str>,
    metadata: &[(&str, &str)],
) -> Value {
    todo!("port")
}
