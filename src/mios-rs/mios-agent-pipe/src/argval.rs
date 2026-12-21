// AI-hint: Looks up a verb's arguments by name or synonym and checks them against the values mios.toml allows.
// AI-related: usr/lib/mios/agent-pipe/mios_argval.py
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

/// The first non-empty value under the argument's own name or a synonym: a list as it is, anything else as a string; `""` when none.
pub fn arg_with_synonyms(app: &Arc<App>, tool: &str, canonical: &str, args: &Value) -> Value {
    todo!("port")
}

/// The refusal text when an argument is outside its declared `enum`.
pub fn validate_enum_args(app: &Arc<App>, tool: &str, args: &Value) -> Option<String> {
    todo!("port")
}
