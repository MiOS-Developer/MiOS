// AI-hint: Saved KV slots of llama.cpp servers: gives a conversation its slot, pages its state in and out, and copies it to a parallel node.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/kvfork.rs, usr/share/mios/llamacpp/mios-llm-light.yaml
use super::{list, lock, Knobs, KvForkParent, Lane};
use crate::{
    app::{App, Part},
    ctx, http,
    kernel::config::env_str,
    kvfork, py,
    routing::endpoints::endpoint_is_llamacpp,
    server::registries::{conv_key, ConvKey},
};
use mios_runtime::port::mios_cron_schedule::md5;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::sync::OwnedMutexGuard;

/// `_KV_RESIDENT`: the conversation each llama.cpp slot (`base#slot`) holds, None after it was saved and unloaded.
#[derive(Default)]
pub struct KvResident(Mutex<HashMap<String, Option<String>>>);

impl Part for KvResident {
    fn build(_app: &App) -> Self {
        KvResident::default()
    }
}

impl KvResident {
    fn get(&self, slot: &str) -> Option<String> {
        lock(&self.0).get(slot).cloned().flatten()
    }

    fn put(&self, slot: String, conv: Option<String>) {
        lock(&self.0).insert(slot, conv);
    }

    /// How many slots have been used, unloaded ones included.
    pub fn slots(&self) -> usize {
        lock(&self.0).len()
    }

    /// The conversations now held in a slot, whose snapshot files must be kept.
    pub fn conversations(&self) -> Vec<String> {
        lock(&self.0)
            .values()
            .flatten()
            .filter(|conv| !conv.is_empty())
            .cloned()
            .collect()
    }
}

type LightModels = Vec<(Vec<String>, String)>;

#[derive(Default)]
struct SlotState {
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Conversations that have a snapshot from this process.
    saved: Mutex<HashSet<String>>,
    /// Slots of a server, by its root and model.
    counts: Mutex<HashMap<String, u64>>,
    light: Mutex<Option<Arc<LightModels>>>,
}

impl Part for SlotState {
    fn build(_app: &App) -> Self {
        SlotState::default()
    }
}

/// The server's root, where `/slots` is.
fn kv_base(ep: &str) -> &str {
    ep.strip_suffix("/v1").unwrap_or(ep).trim_end_matches('/')
}

/// `(names, command)` of every entry under `models:` in the light lane's model map, in lower case. It reads the
/// plain block layout those files have, not YAML in general.
fn light_models(text: &str) -> LightModels {
    fn scalar(text: &str) -> String {
        let text = text.trim();
        let bare = match text.chars().next() {
            Some(quote @ ('"' | '\'')) => text[1..].split(quote).next(),
            _ => text.split(" #").next(),
        };
        let bare = bare.unwrap_or_default().trim();
        bare.strip_suffix(':').unwrap_or(bare).to_lowercase()
    }
    let mut models = LightModels::new();
    let (mut within, mut entry_indent) = (false, None);
    let (mut field, mut field_indent) = ("", 0);
    for line in text.lines() {
        let words = line.trim();
        let indent = line.len() - line.trim_start().len();
        let in_command = field == "cmd" && indent > field_indent;
        if words.is_empty() || words.starts_with('#') && !in_command {
            continue;
        }
        if indent == 0 {
            within = words.starts_with("models:");
            field = "";
            continue;
        }
        if !within {
            continue;
        }
        if indent <= *entry_indent.get_or_insert(indent) {
            models.push((vec![scalar(words)], String::new()));
            field = "";
            continue;
        }
        let Some((names, command)) = models.last_mut() else {
            continue;
        };
        if in_command {
            command.push(' ');
            command.push_str(&words.to_lowercase());
        } else if let Some(item) = words.strip_prefix("- ") {
            if field == "aliases" {
                names.push(scalar(item));
            }
        } else if let Some((key, rest)) = words.split_once(':') {
            (field, field_indent) = (key, indent);
            match key {
                "cmd" => command.push_str(&rest.to_lowercase()),
                "aliases" => names.extend(
                    rest.split(['[', ']', ','])
                        .map(scalar)
                        .filter(|name| !name.is_empty()),
                ),
                _ => {}
            }
        }
    }
    models
}

/// Whether restoring a slot of this model needs the whole sliding-window cache.
pub(super) async fn is_gemma_or_qwen(app: &Arc<App>, model: &str) -> bool {
    let family = |text: &str| text.contains("gemma") || text.contains("qwen");
    let model = model.to_lowercase();
    if model.is_empty() || family(&model) {
        return !model.is_empty();
    }
    let state = app.part::<SlotState>();
    let known = lock(&state.light).clone();
    let models = match known {
        Some(models) => models,
        None => {
            let path = env_str(
                app,
                "MIOS_LLM_LIGHT_YAML",
                "/usr/share/mios/llamacpp/mios-llm-light.yaml",
            );
            let Ok(text) = tokio::fs::read_to_string(&path).await else {
                return false;
            };
            let models = Arc::new(light_models(&text));
            *lock(&state.light) = Some(models.clone());
            models
        }
    };
    models
        .iter()
        .filter(|(names, _)| names.contains(&model))
        .any(|(names, command)| names.first().is_some_and(|key| family(key)) || family(command))
}

/// Which of `count` slots a conversation uses.
fn slot_of(conv: &str, count: u64) -> u64 {
    let rest = md5(conv.as_bytes()).iter().fold(0, |rest, byte| {
        (rest * 256 + u128::from(*byte)) % u128::from(count.max(1))
    });
    rest as u64
}

/// One llama.cpp slot, the same one for every call of a conversation.
pub(super) struct Slot<'a> {
    app: &'a Arc<App>,
    base: &'a str,
    model: String,
    pub(super) id: u64,
}

impl<'a> Slot<'a> {
    pub(super) async fn of(app: &'a Arc<App>, ep: &'a str, model: String, conv: &str) -> Slot<'a> {
        let base = kv_base(ep);
        let mut slot = Slot {
            app,
            base,
            model,
            id: 0,
        };
        let count = slot.count().await;
        slot.id = slot_of(conv, count);
        slot
    }

    fn key(&self) -> String {
        format!("{}#{}", self.base, self.id)
    }

    /// The server behind the swapping proxy first, when the model is known.
    fn urls(&self, path: &str) -> Vec<String> {
        let direct = format!("{}/{path}", self.base);
        if self.model.is_empty() {
            return vec![direct];
        }
        vec![
            format!("{}/upstream/{}/{path}", self.base, self.model),
            direct,
        ]
    }

    /// How many slots the server has; 1 when it does not say.
    async fn count(&self) -> u64 {
        let state = self.app.part::<SlotState>();
        let key = format!("{}#{}", self.base, self.model);
        if let Some(count) = lock(&state.counts).get(&key) {
            return *count;
        }
        let limit = self.app.part::<Knobs>().kv_timeout_s;
        for url in self.urls("slots") {
            let Ok(response) = http::get(url).timeout(limit).send().await else {
                continue;
            };
            if response.status != 200 {
                continue;
            }
            let slots = response.json().await.unwrap_or_default();
            if !list(&slots).is_empty() {
                let count = list(&slots).len() as u64;
                lock(&state.counts).insert(key, count);
                return count;
            }
        }
        1
    }

    /// Save or restore `conv`; false when the server did not.
    pub(super) async fn act(&self, action: &str, conv: &str) -> bool {
        let mut query = format!("action={action}");
        let mut body = json!({"filename": kvfork::kv_filename(conv)});
        if action == "restore" && is_gemma_or_qwen(self.app, &self.model).await {
            query.push_str("&swa_full=true&--swa-full=true");
            body["swa_full"] = true.into();
            body["--swa-full"] = true.into();
        }
        let limit = self.app.part::<Knobs>().kv_timeout_s;
        for url in self.urls(&format!("slots/{}", self.id)) {
            let request = http::post(format!("{url}?{query}"), &body).timeout(limit);
            if request.send().await.is_ok_and(|reply| reply.status == 200) {
                return true;
            }
        }
        false
    }

    /// Nobody else uses the slot while this is held.
    async fn hold(&self) -> OwnedMutexGuard<()> {
        let one = lock(&self.app.part::<SlotState>().locks)
            .entry(self.key())
            .or_default()
            .clone();
        one.lock_owned().await
    }

    async fn save(&self, conv: &str) {
        self.act("save", conv).await;
        lock(&self.app.part::<SlotState>().saved).insert(conv.to_owned());
    }

    /// Save what another conversation left in the slot. False when `conv` is already there.
    async fn make_room(&self, conv: &str) -> bool {
        let residents = self.app.part::<KvResident>();
        match residents.get(&self.key()) {
            Some(resident) if resident == conv => false,
            Some(resident) => {
                self.save(&resident).await;
                residents.put(self.key(), None);
                true
            }
            None => true,
        }
    }

    async fn has_snapshot(&self, conv: &str) -> bool {
        if lock(&self.app.part::<SlotState>().saved).contains(conv) {
            return true;
        }
        let dir = &self.app.part::<Knobs>().kv_slots_dir;
        !dir.is_empty()
            && tokio::fs::try_exists(Path::new(dir).join(kvfork::kv_filename(conv)))
                .await
                .unwrap_or(false)
    }
}

/// A slot that holds this call's conversation until the call ends.
pub(super) struct Paged<'a> {
    slot: Slot<'a>,
    conv: String,
    _held: OwnedMutexGuard<()>,
}

impl Paged<'_> {
    pub(super) async fn save(self) {
        self.slot.save(&self.conv).await;
    }
}

impl Lane<'_> {
    fn pages(&self) -> bool {
        self.app.part::<Knobs>().kv_paging
            && endpoint_is_llamacpp(self.app, self.ep, self.cfg, self.engine)
    }

    /// Put the conversation's saved state into its slot, saving first what was there.
    pub(super) async fn page_in(&self) -> Option<Paged<'_>> {
        let conv = conv_key();
        if conv.is_empty() || !self.pages() {
            return None;
        }
        let model = py::str_or_empty(&self.cfg["model"]);
        let slot = Slot::of(self.app, self.ep, model, &conv).await;
        let _held = slot.hold().await;
        if slot.make_room(&conv).await {
            if slot.has_snapshot(&conv).await {
                slot.act("restore", &conv).await;
            }
            let residents = self.app.part::<KvResident>();
            residents.put(slot.key(), Some(conv.clone()));
        }
        Some(Paged { slot, conv, _held })
    }

    /// Give a parallel node its own copy of the parent conversation's state; without one it starts cold.
    pub(super) async fn fork_conversation(&self, name: &str) {
        let parent = ctx::get::<KvForkParent>().map_or_else(String::new, |parent| parent.0);
        if !self.app.part::<Knobs>().kv_fork
            || parent.is_empty()
            || parent == conv_key()
            || !self.pages()
        {
            return;
        }
        let child = format!("{parent}#fork:{name}");
        if kvfork::validate_fork(&parent, &child).is_err() {
            return;
        }
        let model = py::str_or_empty(&self.cfg["model"]);
        let slot = Slot::of(self.app, self.ep, model, &child).await;
        let _held = slot.hold().await;
        slot.make_room(&child).await;
        let mut worked = [false; 2];
        for (ok, (action, conv)) in worked.iter_mut().zip(kvfork::plan_fork(&parent, &child)) {
            *ok = slot.act(action, &conv).await;
        }
        if kvfork::fork_outcome(worked[0], worked[1]).0 {
            let residents = self.app.part::<KvResident>();
            residents.put(slot.key(), Some(child.clone()));
            lock(&self.app.part::<SlotState>().saved).insert(child.clone());
            ctx::set(ConvKey(child));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversation_uses_the_slot_the_python_gave_it() {
        let slots = |conv| [1, 2, 3, 4, 7, 4096].map(|count| slot_of(conv, count));
        assert_eq!(slots("default"), [0, 0, 2, 2, 4, 1666]);
        assert_eq!(slots("chat-é漢"), [0, 1, 1, 3, 6, 3939]);
    }
}
