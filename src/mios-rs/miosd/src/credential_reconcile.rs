// AI-hint: Native Rust credential reconciler core (task_3797): surface allowlist, restart-unit mapping, SHA-256 fingerprint ledger comparison, and check/apply reconcile planning ported from usr/lib/mios/mios_credentials.py.
// AI-related: usr/lib/mios/mios_credentials.py, usr/libexec/mios/mios-credential, usr/share/mios/mios.toml

use sha2::{Digest, Sha256};
use toml::Value;

/// Password/credential surfaces reconciled by `mios-credential apply`.
pub const SURFACES: &[&str] = &["portal", "forge", "code_server", "ttyd", "owui", "shadow"];

/// Key and second-factor surfaces reconciled alongside password surfaces.
pub const KEY_SURFACES: &[&str] = &["ssh", "ssh_ca", "ssh_host_trust", "second_factor"];

/// Planned reconciliation outcome for a single credential surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconcileAction {
    Unchanged,
    Apply,
    Drift,
}

/// Read and validate `[security.credential_apply].surfaces` from the merged SSOT.
/// Fails closed if the list is missing, empty, or contains an unknown surface name.
pub fn enabled_surfaces(doc: &Value) -> Result<Vec<String>, String> {
    let raw = doc
        .get("security")
        .and_then(|s| s.get("credential_apply"))
        .and_then(|c| c.get("surfaces"))
        .and_then(Value::as_array)
        .ok_or_else(|| "missing [security.credential_apply].surfaces".to_string())?;
    if raw.is_empty() {
        return Err("[security.credential_apply].surfaces must not be empty".to_string());
    }
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let name = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "[security.credential_apply].surfaces entries must be non-empty strings".to_string()
            })?;
        if !SURFACES.contains(&name) && !KEY_SURFACES.contains(&name) {
            return Err(format!(
                "unknown credential surface '{name}' in [security.credential_apply].surfaces"
            ));
        }
        out.push(name.to_string());
    }
    Ok(out)
}

/// Canonical restart unit keys for a surface change (mirrors `_RESTART_KEYS` in mios_credentials.py).
pub fn restart_keys_for_surface(surface: &str) -> &'static [&'static str] {
    match surface {
        "portal" => &["agent_pipe"],
        "code_server" => &["code_server"],
        "ttyd" => &["ttyd_bash", "ttyd_powershell"],
        _ => &[],
    }
}

/// Compute a non-reversible SHA-256 hex fingerprint for a `(surface, user, secret)` triple.
/// Plaintext secrets are never persisted or logged.
pub fn surface_fingerprint(surface: &str, user: &str, secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(surface.as_bytes());
    hasher.update([0u8]);
    hasher.update(user.as_bytes());
    hasher.update([0u8]);
    hasher.update(secret.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Decide whether a surface is unchanged, drifted (`check_only = true`), or requires apply.
pub fn plan_surface_reconcile(
    recorded_fp: Option<&str>,
    current_fp: &str,
    check_only: bool,
) -> ReconcileAction {
    if recorded_fp == Some(current_fp) {
        ReconcileAction::Unchanged
    } else if check_only {
        ReconcileAction::Drift
    } else {
        ReconcileAction::Apply
    }
}
