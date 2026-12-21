// AI-hint: The mios command's chat: AI settings, per-terminal sessions, streaming answers with grouped thinking, and local tools.
// AI-related: usr/bin/mios
#![allow(unused_imports, dead_code)]
use super::common::*;
use crate::{arr, obj};
use mios_runtime::support::{self, Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::Duration,
};

/// One prompt to the gateway, streamed to the terminal; the exit status. ARGS is the whole argv, as in Python's main.
pub fn chat_main(_args: &[String]) -> i32 {
    unported()
}
/// Python's load_session / save_session, for the launch follow-ups in verbs.rs.
pub fn load_session() -> Json {
    unported()
}
pub fn save_session(_session: Json) {
    unported()
}
