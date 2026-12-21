// AI-hint: The `mios agents` command: installed clients, observation streams and snapshots, agent cards, and the monitor launch.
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

pub fn monitor_ui_request() -> Res<Json> {
    unported()
}
/// TAGGED is the tmux context whose pane tags are cleared once the CLI exits.
pub fn run_agent_cli(_argv: Vec<String>, _tagged: Option<&Json>) -> Res<i32> {
    unported()
}
pub fn run_monitor_ui(_mode: &str, _chooser_only: bool, _on_success: Option<&[&str]>) -> Res<i32> {
    unported()
}
pub fn agent_cli_main(_args: &[String]) -> Res<i32> {
    unported()
}
