// AI-hint: Start one admitted worker in its pane and hand the wait to the native waiter.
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

/// Exec the native waiter with PLAN; returns only when it is unavailable, as in the Python.
pub fn hold(_plan: &Json) -> Res<()> {
    unported()
}
pub fn replace_process(_argv: &[String]) -> Res<i32> {
    unported()
}
pub fn bootstrap(_argv: &[String]) -> Res<i32> {
    unported()
}
pub fn run_cli(_argv: Vec<String>, _held: bool) -> Res<i32> {
    unported()
}
