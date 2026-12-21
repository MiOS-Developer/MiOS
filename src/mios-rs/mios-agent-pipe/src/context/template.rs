// AI-hint: Renders a verb's command template from mios.toml into the shell line the broker runs, quoting every value.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/template.py
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

/// None when the template is empty, a required `{arg!}` is missing or the line comes out blank.
pub fn template_to_cmd(app: &Arc<App>, tool: &str, template: &str, args: &Value) -> Option<String> {
    todo!("port")
}
