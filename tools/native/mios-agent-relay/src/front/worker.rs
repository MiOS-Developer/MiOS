// AI-hint: The native worker tools: their rows and the call that admits, reports, stops or adopts a worker.
// AI-related: usr/lib/mios/mios_worker_launch.py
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

pub fn tool_rows() -> Vec<Json> {
    unported()
}
/// Never fails: a refusal is {"state": "blocked", "blocker": CODE}.
pub fn call(_name: &str, _args: &Json) -> Json {
    unported()
}
