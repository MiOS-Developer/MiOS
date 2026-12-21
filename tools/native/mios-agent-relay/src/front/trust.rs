// AI-hint: Command-template safety, deploy-folder checks, worktree creation and per-CLI folder trust.
// AI-related: usr/libexec/mios/mios-mcp-server, usr/lib/mios/mios_worker_launch.py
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

pub fn assert_safe_command_template(_template: &str) -> Res<()> {
    unported()
}
pub fn verify_deploy_folder(_raw_path: &str) -> Res<String> {
    unported()
}
pub fn verify_deploy_folder_trust(_agent: &str, _canon_wt: &str) -> Res<()> {
    unported()
}
/// [mcp.tmux.workspace.worktrees] checkouts under `home`.
pub fn configured_checkouts(_data: &Json, _home: &str) -> Vec<PathBuf> {
    unported()
}
/// (worktree, revision, created)
pub fn ensure_head_worktree(_agent: &str, _data: &Json) -> Res<(String, String, bool)> {
    unported()
}
pub fn ensure_worker_worktree(
    _head_worktree: &str,
    _worker_id: &str,
    _revision: &str,
    _data: &Json,
    _home: &str,
) -> Res<String> {
    unported()
}
pub fn verify_trusted_worktree(
    _ledger: &super::ledger::Ledger,
    _row: &Json,
    _cfg: &Json,
    _require_clean: bool,
) -> Res<Json> {
    unported()
}
pub fn worker_folder_trust(
    _agent: &str,
    _execution: &str,
    _canon_wt: &str,
    _argv: &[String],
) -> Res<Json> {
    unported()
}
