// AI-hint: Negotiates how delegation messages travel between agents: the reasoning profile on the agent card and the compact semantic frame, with plain text for peers that lack it.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/payload_negotiation.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_client.rs, usr/share/mios/ai/v1/agent-card.schema.json
use serde_json::{json, Value};

pub const FORMAT_TEXT: &str = "text";
pub const FORMAT_SEMANTIC_FRAME: &str = "semantic-frame";
pub const TEXT_MEDIA_TYPE: &str = "text/plain";
pub const SEMANTIC_FRAME_MEDIA_TYPE: &str = "application/vnd.mios.semantic-frame+json";
pub const SEMANTIC_FRAME_VERSION: i64 = 1;
pub const SEMANTIC_FRAME_EXTENSION_URI: &str = "urn:mios:a2a:ext:semantic-frame:v1";
pub const REASONING_PROFILE_EXTENSION_URI: &str = "urn:mios:a2a:ext:reasoning-profile:v1";
pub const FRAME_KIND_REQUEST: &str = "req";
pub const FRAME_KIND_RESULT: &str = "res";
pub const FRAME_STATUS_OK: &str = "ok";
pub const FRAME_STATUS_ERROR: &str = "err";

/// A configured switch: null and unknown words give `default`, an empty string is off.
pub fn as_bool(value: &Value, default: bool) -> bool {
    todo!("port")
}

/// `{"effort", "style"}` plus `maxOutputTokens` and `contextWindow` when they are positive.
/// Cleans both our own settings and a peer's card.
pub fn build_reasoning_profile(cfg: &Value) -> Value {
    todo!("port")
}

/// The `capabilities.extensions` array this node publishes; a missing profile publishes the default one.
pub fn card_extensions(profile: Option<&Value>, semantic_frame: bool) -> Value {
    todo!("port")
}

/// None when the card declares no profile, as opposed to a default one.
pub fn peer_reasoning_profile(card: &Value) -> Option<Value> {
    todo!("port")
}

/// `FORMAT_SEMANTIC_FRAME` when this node has it enabled and the card declares a compatible version, else `FORMAT_TEXT`.
pub fn negotiate(card: &Value, enabled: bool) -> &'static str {
    todo!("port")
}

pub fn request_frame(goal: &str, max_tokens: Option<&Value>) -> Value {
    todo!("port")
}

pub fn result_frame(text: &str, ok: bool) -> Value {
    json!({
        "v": SEMANTIC_FRAME_VERSION,
        "k": FRAME_KIND_RESULT,
        "s": if ok { FRAME_STATUS_OK } else { FRAME_STATUS_ERROR },
        "r": text,
    })
}

/// The error is the reason the frame is refused.
pub fn validate_frame(frame: &Value) -> Result<(), String> {
    todo!("port")
}

pub fn frame_part(frame: &Value) -> Value {
    json!({"data": frame, "mediaType": SEMANTIC_FRAME_MEDIA_TYPE})
}

/// The valid frame a message part carries.
pub fn frame_from_part(part: &Value) -> Option<&Value> {
    todo!("port")
}

/// The text a frame stands for, which is also what gets signed; empty for an invalid frame.
pub fn render_frame(frame: &Value) -> String {
    todo!("port")
}

/// The output budget a request frame asks for, at most `ceiling` (0 is no ceiling); 0 when it asks for none.
pub fn frame_max_tokens(frame: Option<&Value>, ceiling: i64) -> i64 {
    todo!("port")
}

/// Whether a SendMessage `configuration` lists the frame media type as accepted output.
pub fn accepts_frame(configuration: &Value) -> bool {
    configuration["acceptedOutputModes"]
        .as_array()
        .is_some_and(|modes| modes.iter().any(|mode| mode == SEMANTIC_FRAME_MEDIA_TYPE))
}

/// The SendMessage `configuration` that asks for a frame reply and still accepts text.
pub fn frame_configuration() -> Value {
    json!({"acceptedOutputModes": [SEMANTIC_FRAME_MEDIA_TYPE, TEXT_MEDIA_TYPE]})
}

/// Whether a refused frame should be sent again as plain text: only when the peer could not take
/// this payload shape, never after an authorization or backend failure.
pub fn should_fallback(rpc_code: Option<&Value>, http_status: Option<u16>) -> bool {
    matches!(http_status, Some(400 | 415 | 422))
        || rpc_code.and_then(Value::as_f64) == Some(-32602.0)
}
