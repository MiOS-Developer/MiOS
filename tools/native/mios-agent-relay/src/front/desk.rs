// AI-hint: Bind the caller's MiOS tmux pane and call the native workspace adapter.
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

pub const AGENT_LAUNCH_PANE_ENV: &str = "MIOS_AGENT_LAUNCH_PANE";
pub const WORKSPACE_OBSERVER_COMMAND: &str = "/usr/bin/mios agents --watch";
/// None when no pane is bound; keys socket, pane, window, session, tmux.
pub fn human_tmux_context(_socket: Option<&str>, _pane: Option<&str>) -> Res<Option<Json>> {
    unported()
}
pub fn agent_tmux_context() -> Res<Option<Json>> {
    unported()
}
/// The relay-delivery child, stopped and reaped when the guard drops.
pub struct Delivery(pub Option<std::process::Child>);
pub fn start_workspace_delivery() -> Res<Delivery> {
    unported()
}
/// `arguments` is the dict of Python's keyword arguments.
pub fn workspace_call(_action: &str, _ui: Option<&Json>, _arguments: Json) -> Res<Json> {
    unported()
}
