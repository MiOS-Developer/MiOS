// AI-hint: Desktop helper panes: allocate, retire, verify and drive witnessed worker panes.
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

/// One helper pane this session owns.
#[derive(Clone, Debug)]
pub struct Slot {
    pub pane: String,
    pub pid: String,
    pub start: Option<u64>,
    pub tty: String,
    pub upstream: i64,
    pub dynamic: bool,
    pub workspace_ui: Json,
}
/// The desktop side of a bridge: its bound pane (`ui`), owner id, helper environment and slots.
pub struct Desktop {
    pub ui: Json,
    pub owner_id: String,
    pub config: Json,
    pub env: Vec<(String, String)>,
    pub slots: Mutex<BTreeMap<i64, Slot>>,
}
impl Desktop {
    /// Python's _visible_allocate; the upstream slot number.
    pub fn allocate(&self, _slot: i64) -> Res<i64> {
        unported()
    }
    /// None retires every slot.
    pub fn retire(&self, _slot: Option<i64>) -> Res<()> {
        unported()
    }
    /// Python's _verify_parked_overflow_pane witness dict.
    pub fn verify_parked(&self, _slot: i64) -> Res<Json> {
        unported()
    }
    /// Python's _call_parked_overflow; a CallToolResult.
    pub fn call_parked(
        &self,
        _upstream: &str,
        _slot: i64,
        _args: &Json,
        _witness: &Json,
        _limit: Option<Duration>,
    ) -> Res<Json> {
        unported()
    }
}
