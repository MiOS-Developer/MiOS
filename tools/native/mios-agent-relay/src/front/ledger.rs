// AI-hint: Worker launch receipts: private atomic ledger, request validation, process and worktree identity.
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

pub const PUBLIC_FIELDS: &[&str] = &[];
pub const RECEIPT_STATES: &[&str] = &[];
pub fn canonical(value: &Json) -> String {
    value.compact(true, true)
}
/// sha256 hex of `canonical(value)`.
pub fn digest(_value: &Json) -> String {
    unported()
}
pub fn public(_record: &Json) -> Json {
    unported()
}
/// The PROFILE_KEYS of this process's environment.
pub fn profile() -> Json {
    unported()
}
pub fn check_profile(_expected: &Json, _actual: &Json, _account_home: &str) -> Res<()> {
    unported()
}
/// (parent pid, start time); refuses another owner's process and a zombie.
pub fn process_identity(_pid: i64) -> Res<(i64, u64)> {
    unported()
}
pub fn descendant(_pid: i64, _ancestor: i64) -> bool {
    unported()
}
pub fn checked_directory(_path: &Path, _private: bool) -> Res<PathBuf> {
    unported()
}
/// (HEAD object id, absolute git common dir) of an owned repository root.
pub fn worktree_identity(_directory: &str) -> Res<(String, String)> {
    unported()
}
pub struct Ledger {
    pub root: PathBuf,
    pub capacity: i64,
}
impl Ledger {
    pub fn new(_root: &Path, _capacity: i64) -> Res<Ledger> {
        unported()
    }
    /// Run `f` under the exclusive store lock.
    pub fn locked<T>(&self, _f: impl FnOnce() -> Res<T>) -> Res<T> {
        unported()
    }
    /// The unlocked read used inside `locked`; None when there is no receipt.
    pub fn get(&self, _launch_id: &str) -> Res<Option<Json>> {
        unported()
    }
    pub fn write(&self, _row: &Json) -> Res<()> {
        unported()
    }
    pub fn retry(&self, _head_id: &str, _args: &Json) -> Res<Option<Json>> {
        unported()
    }
    pub fn reserve(&self, _payload: &Json) -> Res<(Json, bool)> {
        unported()
    }
    /// `fields` is a dict merged into the row when its state is in `allowed`.
    pub fn update(&self, _launch_id: &str, _allowed: &[&str], _fields: Json) -> Res<Json> {
        unported()
    }
    pub fn claim_bootstrap(&self, _launch_id: &str, _pane: &str, _pid: i64) -> Res<Json> {
        unported()
    }
    pub fn write_lease(&self, _launch_id: &str, _token: &str) -> Res<()> {
        unported()
    }
    pub fn read_lease(&self, _launch_id: &str) -> Res<String> {
        unported()
    }
    pub fn remove_lease(&self, _launch_id: &str) -> Res<()> {
        unported()
    }
}
pub fn worker_prompt_templates(_data: &Json) -> Res<Json> {
    unported()
}
pub fn interactive_args(_row: &Json, _templates: &Json) -> Res<Vec<String>> {
    unported()
}
pub fn validate_shape(_args: &Json) -> Res<()> {
    unported()
}
/// `auth_check` is headctx::provider_preflight at the call site.
pub fn validate_request(
    _args: &Json,
    _context: &Json,
    _catalog: &[Json],
    _templates: &Json,
    _max_bytes: i64,
    _account_home: &str,
    _auth_check: &dyn Fn(&Json) -> Res<String>,
) -> Res<Json> {
    unported()
}
pub fn admit(
    _ledger: &Ledger,
    _payload: &Json,
    _dispatch: &dyn Fn(&Json) -> Res<Json>,
) -> Res<Json> {
    unported()
}
pub fn worker_prompt(_row: &Json, _brief: &str) -> String {
    unported()
}
