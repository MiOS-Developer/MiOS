// AI-hint: A small MCP stdio client for the upstream tmux server and caller-owned federation members.
// AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_mcp_federation.py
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

/// One connected child server. Calls may run from several threads at once.
pub struct Client {
    _private: (),
}
impl Client {
    /// Spawn CMD (stdin and stdout are taken over; the caller sets env, cwd and stderr) and negotiate.
    pub fn connect(_cmd: std::process::Command, _timeout: Duration) -> Res<Client> {
        unported()
    }
    pub fn server_info(&self) -> Json {
        unported()
    }
    pub fn list_tools(&self, _timeout: Duration) -> Res<Vec<Json>> {
        unported()
    }
    /// A CallToolResult. Fail::Timeout when no answer came in time (the call is cancelled upstream).
    pub fn call_tool(
        &self,
        _name: &str,
        _arguments: &Json,
        _timeout: Option<Duration>,
    ) -> Res<Json> {
        unported()
    }
    pub fn alive(&self) -> bool {
        unported()
    }
    /// Close stdin, then escalate as the SDK does, and reap the child. Drop does the same.
    pub fn close(&self) {
        unported()
    }
}
