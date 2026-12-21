// AI-hint: Streamable HTTP for the MCP server on loopback, with server card, registry, health and signed-in remote agent control.
// AI-related: usr/libexec/mios/mios-mcp-server
#![allow(unused_imports, dead_code)]
use super::common::*;
use super::proto::Handler;
use crate::{arr, obj};
use mios_runtime::support::{self, Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::Duration,
};

/// Serve HANDLER at /mcp and CONTROL at /mcp/agents until SIGTERM.
pub fn serve_http(
    _handler: Arc<dyn Handler>,
    _control: Arc<dyn Handler>,
    _host: &str,
    _port: u16,
) -> Res<()> {
    unported()
}
