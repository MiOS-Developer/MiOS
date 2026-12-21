// AI-hint: How each agent CLI is started: head brief, launch flags, argument scanning and the native defaults.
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

/// Arguments and environment variables for a launch.
pub type Launch = (Vec<String>, Vec<(String, String)>);

/// (extra arguments, environment) for the head brief.
pub fn head_brief_args(
    _name: &str,
    _head: &Json,
    _user_args: &[String],
) -> Res<Launch> {
    unported()
}
pub fn is_inspection_args(_name: &str, _options: &[String]) -> bool {
    unported()
}
pub fn is_headless_invocation(_name: &str, _user_args: &[String]) -> bool {
    unported()
}
/// (final arguments, head environment)
pub fn prepare_agent_launch_argv(
    _name: &str,
    _row: &Json,
    _user_args: &[String],
    _head_cfg: &Json,
    _is_head: bool,
) -> Res<Launch> {
    unported()
}
pub fn interactive_cloud_args(_name: &str, _argv: &[String], _head_args: &[String]) -> Vec<String> {
    unported()
}
/// (backend, arguments)
pub fn codex_launch_policy(
    _name: &str,
    _argv: &[String],
    _configured_provider: Option<&str>,
    _default_model: &str,
) -> Res<(String, Vec<String>)> {
    unported()
}
/// Drops OPENAI_BASE_URL and OPENAI_API_BASE from this process when they name ENDPOINT.
pub fn clear_mios_openai_override(_endpoint: &str) {
    unported()
}
