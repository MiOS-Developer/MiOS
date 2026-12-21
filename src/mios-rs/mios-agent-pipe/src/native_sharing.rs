// AI-hint: Selects the shared native inference pool only from its signed lease, carried on cluster health and checked by the native verifier; never from HTTP metadata alone.
// AI-related: usr/lib/mios/agent-pipe/mios_native_sharing.py, tools/native/mios-gen/src/native_sharing.rs, src/mios-rs/mios-agent-pipe/src/kernel/clusterhealth.rs
use crate::{app::App, kernel::config as settings};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{path::Path, sync::Arc};

pub const MAX_CARRIER_BYTES: usize = 65536;

/// A configured shared native pool has no currently verified serving lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativePoolUnavailable;

impl std::fmt::Display for NativePoolUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the shared native inference pool has no verified current lease")
    }
}
impl std::error::Error for NativePoolUnavailable {}

/// `[llamacpp.sharing]`, {} when it is absent.
pub fn config(app: &Arc<App>) -> Value {
    settings::toml_section(app, "llamacpp.sharing")
}

pub fn enabled(app: &Arc<App>) -> bool {
    config(app)["enabled"] == true
}

pub fn primary_enabled(app: &Arc<App>) -> bool {
    enabled(app) && config(app)["route_primary"] == true
}

/// The bytes of a small file that only root can have written, at a canonical absolute path. Blocking.
pub fn protected(path: &Path) -> Result<Vec<u8>, String> {
    todo!("port")
}

/// This machine's own signed lease (`payload` and `signature` only) when it produces one. Blocking.
pub fn local_carrier(app: &Arc<App>) -> Option<Value> {
    todo!("port")
}

/// Endpoint and model of the pinned pool, None when sharing is off. An invalid lease is an error.
pub fn selected<'a>(
    app: &'a Arc<App>,
) -> BoxFuture<'a, Result<Option<(String, String)>, NativePoolUnavailable>> {
    Box::pin(async move { todo!("port") })
}
