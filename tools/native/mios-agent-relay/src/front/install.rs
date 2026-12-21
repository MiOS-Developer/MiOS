// AI-hint: Install and verify the agent CLIs and the vendored native tools, and resolve a trusted native executable.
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

pub fn is_opencode_v2_banner(_version: &str) -> bool {
    unported()
}
pub fn install_agent_clis() -> Res<()> {
    unported()
}
pub fn install_native(_source_root: &Path, _target_root: &Path) -> Res<()> {
    unported()
}
pub fn validate_native_executable(_raw: &str, _source: &str, _name: &str) -> Res<String> {
    unported()
}
pub fn resolve_native_agent_executable(_cfg_cli: &Json, _row: &Json) -> Res<String> {
    unported()
}
