// AI-hint: Native goal delivery to a headless worker over its JSON-RPC stdio server, with checkpoint sync.
// AI-related: usr/lib/mios/mios_worker_launch.py
#![allow(unused_imports, dead_code)]
use super::common::*;
use super::ledger::Ledger;
use crate::{arr, obj};
use mios_runtime::support::{self, Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::Duration,
};

pub fn head_goal(_row: &Json, _mail: &Json) -> Res<Json> {
    unported()
}
/// Python's PaneServer lifecycle for a headless worker, as bootstrap/run_cli use it: serve CHILD until it exits.
pub fn serve_pane(_child: std::process::Child, _row: Json, _ledger: &Ledger) -> Res<i32> {
    unported()
}
