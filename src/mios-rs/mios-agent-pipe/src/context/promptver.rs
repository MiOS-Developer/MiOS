// AI-hint: Counts the versions of each named system prompt by content hash, for drift detection.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/promptver.py
use crate::{
    app::{App, Part},
    py,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

const HISTORY: usize = 8;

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
    fn held(&self) -> MutexGuard<'_, BTreeMap<String, Prompt>> {
        self.prompts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The version rises only when the content differs from what is registered.
    pub fn register(&self, name: &str, content: &str) {
        let digest = Sha256::digest(content.as_bytes());
        let hash: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
        let mut prompts = self.held();
        let (version, history) = match prompts.get(name) {
            Some(old) if old.hash == hash => return,
            Some(old) => (old.version + 1, HISTORY.min(old.history + 1)),
            None => (1, 0),
        };
        let prompt = Prompt {
            version,
            hash,
            len: py::len(content),
            history,
        };
        prompts.insert(name.to_owned(), prompt);
    }

    /// `{name: {version, hash, len, history}}` sorted by name; never the prompt text.
    pub fn snapshot(&self) -> Value {
        let row = |p: &Prompt| json!({"version": p.version, "hash": p.hash, "len": p.len, "history": p.history});
        let prompts = self.held();
        Value::Object(prompts.iter().map(|(n, p)| (n.clone(), row(p))).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_counts_changes_of_content_and_history_is_bounded() {
        let app = App::for_test("", &[]);
        let registry = app.part::<PromptRegistry>();
        for text in ["You are caf\u{e9}.", "You are caf\u{e9}.", "changed"] {
            registry.register("router", text);
        }
        registry.register("polish", "You are caf\u{e9}.");
        let router = json!({"version": 2, "hash": "d67e2e944994", "len": 7, "history": 1});
        let polish = json!({"version": 1, "hash": "cb2eb430d918", "len": 13, "history": 0});
        assert_eq!(
            registry.snapshot().to_string(),
            json!({"polish": polish, "router": router}).to_string()
        );
        for n in 0..20 {
            registry.register("polish", &n.to_string());
        }
        let polish = &registry.snapshot()["polish"];
        assert_eq!(
            (&polish["version"], &polish["history"]),
            (&json!(21), &json!(8))
        );
    }
}
