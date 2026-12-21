// AI-hint: Loads the revocation list file, checks caller keys against it and adds revoked ids to it.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_crl.py, usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py, src/mios-rs/mios-agent-pipe/src/identity/crl.rs
use crate::{
    app::{App, Part},
    identity::crl::Crl,
    kernel::config,
};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::SystemTime,
};

/// a2a.py's `_CRL_PATH` and `_CRL_CACHE`.
pub struct CrlStore {
    path: PathBuf,
    /// The list last read and the file time it had; no time forces a new read.
    cache: Mutex<(Option<SystemTime>, Option<Arc<Crl>>)>,
}

impl Part for CrlStore {
    fn build(app: &App) -> Self {
        CrlStore {
            path: config::env_str(app, "MIOS_CRL_PATH", "/usr/share/mios/ai/v1/crl.json").into(),
            cache: Mutex::default(),
        }
    }
}

/// The current list, read again when the file changed; without a readable file, the last one or an empty one.
pub fn load_crl(app: &Arc<App>) -> Arc<Crl> {
    todo!("port")
}

/// Adds ids to the file and reloads it; returns how many were new, or why the file could not be written.
pub fn crl_persist_revoke(app: &Arc<App>, ids: &[String]) -> std::io::Result<usize> {
    todo!("port")
}

/// `entry` is the caller's record, whose id, kid, fingerprint and principal are checked too.
pub fn caller_key_revoked(app: &Arc<App>, token: &str, entry: Option<&Value>) -> bool {
    todo!("port")
}

/// The ids a revoke request names; a raw token becomes its fingerprint.
pub fn revoke_ids_from_body(body: &Value) -> Vec<String> {
    todo!("port")
}
