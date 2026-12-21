// AI-hint: The checkpoints agents leave for each other within one chat, and the per-session store of tool outputs that remembers whether any was tainted.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/scratchpad.py, src/mios-rs/mios-agent-pipe/src/routing/gateway_queue.rs
use crate::{
    app::{App, Part},
    kernel::config::env_str,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// Seconds since the epoch.
    pub ts: f64,
    pub agent: String,
    pub lane: String,
    pub phase: String,
    pub note: String,
}

#[derive(Default)]
pub struct Scratchpads {
    /// Each chat's notes, the least recently used chat first.
    chats: Mutex<VecDeque<(String, VecDeque<Note>)>>,
    rehydrated: Mutex<HashSet<String>>,
}

impl Part for Scratchpads {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// The chat a request body belongs to: metadata.chat_id, metadata.session_id, chat_id, else `fallback`.
pub fn scratchpad_key(body: &Value, fallback: &str) -> String {
    todo!("port")
}

/// `_scratchpad_for(key).appendleft(note)`: put a note before the chat's others, dropping the newest when full.
pub fn scratchpad_prepend(app: &Arc<App>, key: &str, note: Note) {
    todo!("port")
}

/// Load a chat's notes from the database the first time it is seen after a restart.
pub fn scratchpad_rehydrate<'a>(app: &'a Arc<App>, key: &'a str) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// Add a note to the current chat; `lane` and `phase` may be empty.
pub fn scratchpad_note(app: &Arc<App>, agent: &str, text: &str, lane: &str, phase: &str) {
    todo!("port")
}

/// The current chat's recent notes as a system-prompt block, or "" when there are none.
pub fn scratchpad_render(app: &Arc<App>) -> String {
    todo!("port")
}

/// `SQLITE_VEC_ENABLE`: whether sessions keep a store of their tool outputs.
pub fn sqlite_vec_enable(app: &App) -> bool {
    matches!(
        env_str(app, "MIOS_CONVERGE_MEMORY_SQLITE_VEC_ENABLE", "false")
            .to_lowercase()
            .as_str(),
        "true" | "1" | "yes" | "on"
    )
}

/// One session's open store: the (conn, path) pair of the Python.
pub struct VecScratch {
    path: PathBuf,
}

/// None when the store is switched off.
pub fn create_scratchpad<'a>(
    app: &'a Arc<App>,
    session_id: &'a str,
    scratchpad_dir: &'a str,
) -> BoxFuture<'a, Result<Option<VecScratch>, String>> {
    Box::pin(async move { todo!("port") })
}

/// Close the store and delete its file.
pub fn destroy_scratchpad(store: VecScratch) -> BoxFuture<'static, ()> {
    Box::pin(async move { todo!("port") })
}

pub fn vec_insert<'a>(
    store: &'a VecScratch,
    content: &'a str,
    embedding: &'a [f32],
    tainted: bool,
) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async move { todo!("port") })
}

/// Whether the session's store holds a tainted output; false when it is off, missing or unreadable.
pub fn has_tainted<'a>(
    app: &'a Arc<App>,
    session_id: &'a str,
    scratchpad_dir: &'a str,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}
