// AI-hint: Project the MiOS MCP server, skills and command wrappers into every agent CLI's own configuration.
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

pub fn project_agent_clients(_home: Option<&Path>) -> Res<()> {
    unported()
}
pub fn project_agent_wrappers(_cfg: Option<&Json>) -> Res<()> {
    unported()
}
