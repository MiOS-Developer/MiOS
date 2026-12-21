// AI-hint: Builds the high-privilege and always-taint verb sets from the built-in names plus those mios.toml adds; configuration can never remove one.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/secset.py, src/mios-rs/mios-agent-pipe/src/server/settings.rs
use serde_json::Value;
use std::collections::BTreeSet;

/// `ssot_extra` is `[security].firewall_high_privilege_verbs`, Null when unset.
pub fn high_privilege_set(curated: &[&str], ssot_extra: &Value) -> BTreeSet<String> {
    todo!("port")
}

/// `ssot_extra` is `[security].taint_verbs`, Null when unset.
pub fn taint_verb_set(builtin: &[&str], ssot_extra: &Value) -> BTreeSet<String> {
    todo!("port")
}

/// Which high-privilege verbs are built in and which mios.toml added, for the cluster health report.
pub fn provenance(curated: &[&str], ssot_extra: &Value) -> Value {
    todo!("port")
}
