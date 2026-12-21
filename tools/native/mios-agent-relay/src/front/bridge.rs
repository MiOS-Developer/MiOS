// AI-hint: One private or desktop terminal bridge per MCP session over the upstream tmux server.
// AI-related: usr/libexec/mios/mios-mcp-server
#![allow(unused_imports, dead_code)]
use super::common::*;
use super::panes::Desktop;
use crate::{arr, obj};
use mios_runtime::support::{self, Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::Duration,
};

pub struct Bridge {
    pub config: Json,
    pub desktop: Option<Desktop>,
}
impl Bridge {
    /// Validates the policy like Python's __init__; nothing is started.
    pub fn new(_config: Json, _desktop: bool) -> Res<Arc<Bridge>> {
        unported()
    }
    pub fn start(&self) -> Res<()> {
        unported()
    }
    /// The exported rows; empty before `start` or when disabled.
    pub fn tools(&self) -> Vec<Json> {
        unported()
    }
    pub fn visible(&self) -> Option<Json> {
        unported()
    }
    /// A CallToolResult for one mios_tmux_* tool.
    pub fn call(self: &Arc<Self>, _name: &str, _args: &Json) -> Res<Json> {
        unported()
    }
    /// Python's _upstream_call, for nested.rs.
    pub fn upstream_call(
        &self,
        _upstream: &str,
        _args: Json,
        _limit: Option<Duration>,
    ) -> Res<Json> {
        unported()
    }
    /// The JSON object of a CallToolResult (Python's _payload).
    pub fn payload(_result: &Json) -> Json {
        unported()
    }
    /// Reserve a proven-free slot and run F while its lock is held.
    pub fn with_nested_slot<T>(
        &self,
        _requested: Option<i64>,
        _f: impl FnOnce(i64) -> Res<T>,
    ) -> Res<T> {
        unported()
    }
    pub fn schedule_retirement(self: &Arc<Self>, _slot: i64, _completed: bool) {
        unported()
    }
    pub fn close(&self) {
        unported()
    }
}
