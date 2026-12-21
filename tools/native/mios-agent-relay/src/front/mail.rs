// AI-hint: Head and worker relay mail: bound leases, inbox paging, peer notes, review requests and tool projection.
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

/// (head_id, generation, socket, head_pane)
pub type HeadKey = (String, String, String, String);
/// The private relay lease of each head this process is bound to.
pub static HEAD_LEASES: Mutex<BTreeMap<HeadKey, String>> = Mutex::new(BTreeMap::new());
pub fn bound_head() -> Res<Option<HeadKey>> {
    unported()
}
pub fn head_mail(_binding: &HeadKey, _name: &str, _args: &Json) -> Res<Json> {
    unported()
}
pub fn project_relay_rows(_rows: Vec<Json>) -> Res<Vec<Json>> {
    unported()
}
pub fn peer_rosters(_directory: &Path, _head: Option<&str>) -> Res<Json> {
    unported()
}
pub fn peer_wake_ids(_directory: &Path, _row: &Json, _mail: &Json, _now: f64) -> Res<Vec<String>> {
    unported()
}
pub fn peer_note(_directory: &Path, _row: &Json, _args: &Json, _now: f64) -> Res<Json> {
    unported()
}
pub fn exclude_peer_claims(_eligible: Vec<Json>, _rows: &[Json], _rosters: &Json) -> Vec<Json> {
    unported()
}
pub fn claim_index(_rows: &[Json]) -> Json {
    unported()
}
pub fn recovery_entry(_row: &Json, _claim: &Json, _reason: &str, _inbox: &Json) -> Json {
    unported()
}
pub fn review_requests(_row: &Json, _agent: &Json, _reports: &[Json], _now: f64) -> Json {
    unported()
}
pub fn relay_args(_row: &Json, _name: &str, _args: &Json, _token: &str) -> Res<Json> {
    unported()
}
