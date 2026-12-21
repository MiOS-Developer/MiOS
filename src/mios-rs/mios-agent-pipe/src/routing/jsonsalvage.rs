// AI-hint: Reads the JSON object out of a small model's answer, repairing the usual mistakes (comments, trailing commas, missing brackets).
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/jsonsalvage.py
use serde_json::Value;

/// The object found in `content`, always a `Value::Object`; None when nothing can be saved.
pub fn loads_lenient(content: &str) -> Option<Value> {
    todo!("port")
}
