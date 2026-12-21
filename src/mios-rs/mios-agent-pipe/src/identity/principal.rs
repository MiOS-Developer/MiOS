// AI-hint: Signs and verifies this service's agent passports, and the signed "on whose behalf" block of delegated agent messages.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/identity/principal.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use crate::app::{App, Part};
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

/// The message metadata key that carries the delegation block.
pub const METADATA_KEY: &str = "mios_principal";

/// Keys already read from disk.
#[derive(Default)]
pub struct PassportKeys {
    /// Read once; None inside when signing is off or the key is missing or unusable.
    private: OnceLock<Option<SigningKey>>,
    public: Mutex<HashMap<String, VerifyingKey>>,
}

impl Part for PassportKeys {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

/// `{"claims", "passport"}`, signed as this service (Python's `agent` and `sign_fn` arguments);
/// `passport` is null when no key is provisioned.
pub fn build_metadata(
    app: &Arc<App>,
    principal: &str,
    peer_id: &str,
    context_id: Option<&str>,
    text: &str,
) -> Value {
    todo!("port")
}

/// (verdict, reason, claims); the verdict is None when the metadata has no delegation block.
pub fn verify(
    app: &Arc<App>,
    metadata: Option<&Value>,
    delivered_text: &str,
) -> (Option<bool>, String, Value) {
    todo!("port")
}

pub fn passport_load_priv(app: &Arc<App>) -> Option<SigningKey> {
    todo!("port")
}

pub fn passport_kid(app: &Arc<App>) -> String {
    todo!("port")
}

pub fn passport_load_public(app: &Arc<App>, agent: &str) -> Option<VerifyingKey> {
    todo!("port")
}

/// The passport envelope for a row, or None when signing is off or has no key.
pub fn passport_sign(app: &Arc<App>, table: &str, fields: &Value) -> Option<Value> {
    todo!("port")
}

/// (ok, reason); `payload` is the (table, fields) the envelope must have been signed over.
pub fn passport_verify(
    app: &Arc<App>,
    envelope: &Value,
    payload: Option<(&str, &Value)>,
) -> (bool, String) {
    todo!("port")
}
