// AI-hint: Recognises Open WebUI's background task prompts and takes the person's own question out of its templates.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/owui.py, src/mios-rs/mios-agent-pipe/src/routing/chat.rs

/// True for a title, tags, follow-up, autocomplete, search-query or summary prompt, which must skip planning.
pub fn is_owui_task_prompt(text: &str) -> bool {
    todo!("port")
}

/// The person's question without the template around it; `text` itself when there is no template.
pub fn strip_owui_scaffold(text: &str) -> String {
    todo!("port")
}
