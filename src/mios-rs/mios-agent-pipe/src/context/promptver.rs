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
        #[rustfmt::skip]
        let registered = [
            ("router", "SYSTEM: classify the prompt", 1, "3d2c8aa49d54", 27, 0),
            ("router", "SYSTEM: classify the prompt v2", 2, "e81733a448be", 30, 1),
            ("refine", "v1 text", 1, "8cd8b7aa58f0", 7, 0),
            ("refine", "v1 text", 1, "8cd8b7aa58f0", 7, 0),
            ("refine", "v2 text edited", 2, "1919b5dc4f8a", 14, 1),
            ("polish", "p1", 1, "f64551fcd6f0", 2, 0),
            ("accent", "You are caf\u{e9}.", 1, "cb2eb430d918", 13, 0),
            ("accent", "You are caf\u{e9}.", 1, "cb2eb430d918", 13, 0),
            ("accent", "changed", 2, "d67e2e944994", 7, 1),
            ("abc", "abc", 1, "ba7816bf8f01", 3, 0),
            ("abd", "abd", 1, "a52d159f262b", 3, 0),
        ];
        for (name, text, version, hash, len, history) in registered {
            registry.register(name, text);
            // The whole row in its key order, so the prompt's text is never in it.
            assert_eq!(
                registry.snapshot()[name].to_string(),
                json!({"version": version, "hash": hash, "len": len, "history": history})
                    .to_string(),
                "{name}: {text}"
            );
        }
        for n in 0..20 {
            registry.register("polish", &n.to_string());
        }
        let all = registry.snapshot();
        let polish = (&all["polish"]["version"], &all["polish"]["history"]);
        assert_eq!(polish, (&json!(21), &json!(8)), "twenty changes");
        let names: Vec<&String> = all.as_object().unwrap().keys().collect();
        assert_eq!(
            names,
            ["abc", "abd", "accent", "polish", "refine", "router"]
        );
    }
}
