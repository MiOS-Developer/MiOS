// AI-hint: Agent relay tools: catalog rows, state directory, calls into the native relay, static tool annotations.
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

pub fn agent_relay_directory() -> Res<PathBuf> {
    unported()
}
pub fn translation_tools() -> Vec<Json> {
    unported()
}
pub fn agent_relay_tools() -> Res<Vec<Json>> {
    unported()
}
pub fn annotate_static(_rows: &mut [Json]) {
    unported()
}
pub fn agent_relay_call(_name: &str, _arguments: &Json) -> Res<Json> {
    unported()
}
pub fn agent_observation_request() -> Res<Json> {
    unported()
}
pub fn agent_control_call(_action: &str, _fields: Json) -> Res<Json> {
    unported()
}
