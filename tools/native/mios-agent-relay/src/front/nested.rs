// AI-hint: Nested agent runs in a private slot, the head's workspace slots, and the per-client terminal sessions.
// AI-related: usr/libexec/mios/mios-mcp-server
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

/// Python's _TerminalSessions. `http` calls need a session capability.
pub struct Sessions {
    pub default: Arc<super::bridge::Bridge>,
}
impl Sessions {
    pub fn new(_config: Json) -> Res<Arc<Sessions>> {
        unported()
    }
    pub fn enabled(&self) -> bool {
        unported()
    }
    pub fn open(self: &Arc<Self>) -> Res<Json> {
        unported()
    }
    pub fn retire(&self, _token: &str) -> Res<()> {
        unported()
    }
    pub fn call(&self, _name: &str, _args: &Json, _http: bool) -> Res<Json> {
        unported()
    }
    pub fn nested_workflow(&self, _args: &Json, _http: bool) -> Res<Json> {
        unported()
    }
    pub fn workspace_slots(&self, _args: &Json, _http: bool) -> Res<Json> {
        unported()
    }
    pub fn release_workspace_slot(&self, _args: &Json, _http: bool) -> Res<Json> {
        unported()
    }
    pub fn close(&self) {
        unported()
    }
}
