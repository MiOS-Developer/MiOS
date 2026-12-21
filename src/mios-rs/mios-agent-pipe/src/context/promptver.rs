// AI-hint: Counts the versions of each named system prompt by content hash, for drift detection.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/promptver.py
use crate::app::{App, Part};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Mutex};

struct Prompt {
    version: u64,
    hash: String,
    len: usize,
    /// How many replaced versions are remembered (bounded).
    history: usize,
}

/// server.py's `_PROMPT_REGISTRY`: `app.part::<PromptRegistry>()`.
#[derive(Default)]
pub struct PromptRegistry {
    prompts: Mutex<BTreeMap<String, Prompt>>,
}

impl Part for PromptRegistry {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

impl PromptRegistry {
    /// The version rises only when the content differs from what is registered.
    pub fn register(&self, name: &str, content: &str) {
        todo!("port")
    }

    /// `{name: {version, hash, len, history}}` sorted by name; never the prompt text.
    pub fn snapshot(&self) -> Value {
        todo!("port")
    }
}
