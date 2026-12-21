// AI-hint: Stop one owned worker, and adopt external lanes as read-only viewer tiles.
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

pub fn stop_worker(_ctx: &Json, _args: &Json) -> Res<Json> {
    unported()
}
pub fn adopt(_ctx: &Json, _args: &Json) -> Res<Json> {
    unported()
}
pub fn split_tile(_ctx: &Json, _ledger: &Ledger, _row: &Json, _max_slots: i64) -> Res<Json> {
    unported()
}
pub fn worker_slot_budget(_ledger: &Ledger, _ctx: &Json, _max_slots: i64) -> Res<i64> {
    unported()
}
pub fn adopted_status(_ledger: &Ledger, _row: &Json) -> Res<Json> {
    unported()
}
/// Called by nested.rs when a head releases a slot that holds an adopted lane.
pub fn release_adopted_slot(_slot: i64) -> Res<Option<Json>> {
    unported()
}
pub fn viewer_bootstrap(_ledger: &Ledger, _row: &Json, _launch_id: &str) -> Res<i32> {
    unported()
}
