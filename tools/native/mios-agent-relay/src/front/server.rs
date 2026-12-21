// AI-hint: The MiOS MCP application: which tools each session sees and where every call goes.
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

/// Python's _sdk_server handler; owns the sessions, federation and inventory until `close`.
pub struct App {
    _private: (),
}
impl App {
    pub fn new(_terminal_only: bool, _http: bool, _agent_control: bool) -> Res<Arc<App>> {
        unported()
    }
    pub fn close(&self) {
        unported()
    }
}
/// The --federation-status receipt.
pub fn federation_status() -> Json {
    unported()
}
/// "workspace_head", "workspace_worker" or None, from kernel and tmux evidence.
pub fn workspace_witness() -> Option<String> {
    unported()
}
pub fn bind_workspace_stdio(_http: bool) {
    unported()
}
