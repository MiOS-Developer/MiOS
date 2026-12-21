// AI-hint: The verb, recipe and skill catalog from agent-pipe with its cache and SSOT floor, scopes, and dispatch.
// AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_mcp_wire.py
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

pub const SERVER_NAME: &str = "mios-mcp-server";
pub const SERVER_VERSION: &str = "0.1.0";
pub fn agent_pipe_url() -> Res<String> {
    unported()
}
pub fn tool_scope() -> String {
    unported()
}
pub fn protocol_version() -> String {
    unported()
}
pub fn add_scope(_scope: &str) {
    unported()
}
pub fn active_scopes() -> Vec<String> {
    unported()
}
/// Reads common::verified_workspace().
pub fn scope_allows(_name: &str) -> bool {
    unported()
}
pub fn local_worker_tools(_terminal_only: bool, _http: bool, _has_request: bool) -> bool {
    unported()
}
pub fn scope_uses_workspace_only() -> bool {
    unported()
}
pub fn elicit_confirm_tools() -> Vec<String> {
    unported()
}
/// None to proceed, else the refusal text. `elicit(message, schema)` returns (action, content).
pub type Elicit<'a> = dyn Fn(&str, &Json) -> Result<(String, Json), String> + Send + Sync + 'a;
pub fn elicit_gate(_elicit: Option<&Elicit>, _tool: &str, _confirm: &[String]) -> Option<String> {
    unported()
}
pub fn tools_cache_load() -> Option<Arc<Vec<Json>>> {
    unported()
}
pub fn ensure_warm() {
    unported()
}
pub fn refresh_loop() {
    unported()
}
pub fn handle_tools_list() -> Result<Vec<Json>, RpcError> {
    unported()
}
/// `without` is the mios_callers header value passed on to agent-pipe; returns a CallToolResult.
pub fn handle_tools_call(_name: &str, _arguments: &Json, _without: &str) -> Result<Json, RpcError> {
    unported()
}
pub fn handle_resources_list() -> Result<Vec<Json>, RpcError> {
    unported()
}
pub fn handle_resources_read(_uri: &str) -> Result<Vec<Json>, RpcError> {
    unported()
}
pub fn with_output_schema(_tools: Vec<Json>) -> Vec<Json> {
    unported()
}
pub fn server_card(_base_url: &str, _tools: &[Json]) -> Json {
    unported()
}
pub fn registry(_cards: &[Json]) -> Json {
    unported()
}
