// AI-hint: The MCP server protocol: JSON-RPC, version negotiation of both eras, cancellation, elicitation and stdio transport.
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

/// What a tool handler knows about its request.
pub struct Ctx {
    /// Set for a request that came over HTTP.
    pub http: Option<HttpInfo>,
    /// Set when the client declared the elicitation capability and can be asked.
    pub elicit: Option<Box<super::catalog::Elicit<'static>>>,
    pub cancelled: Arc<AtomicBool>,
}
#[derive(Clone, Default)]
pub struct HttpInfo {
    pub without: String,
    pub control_user: Option<String>,
}
/// The application behind the protocol. Lists return the result object without protocol fields the engine adds.
pub trait Handler: Send + Sync {
    fn list_tools(&self, ctx: &Ctx) -> Result<Json, RpcError>;
    fn call_tool(&self, ctx: &Ctx, name: &str, arguments: Json) -> Result<Json, RpcError>;
    fn has_resources(&self) -> bool;
    fn list_resources(&self, ctx: &Ctx) -> Result<Json, RpcError>;
    fn read_resource(&self, ctx: &Ctx, uri: &str) -> Result<Json, RpcError>;
}
/// Serve one client on stdin/stdout until EOF or SIGTERM. The caller releases its own resources after it returns.
pub fn serve_stdio(_handler: Arc<dyn Handler>) -> Res<()> {
    unported()
}
