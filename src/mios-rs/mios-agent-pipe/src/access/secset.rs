// AI-hint: Builds the high-privilege and always-taint verb sets from the built-in names plus those mios.toml adds; configuration can never remove one.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/secset.py, src/mios-rs/mios-agent-pipe/src/server/settings.rs
use crate::py;
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn names(built_in: &[&str]) -> BTreeSet<String> {
    built_in
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

fn added(ssot_extra: &Value) -> BTreeSet<String> {
    ssot_extra
        .as_array()
        .into_iter()
        .flatten()
        .filter(|name| !name.is_null())
        .map(|name| py::str(name).trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

/// `ssot_extra` is `[security].firewall_high_privilege_verbs`, Null when unset.
pub fn high_privilege_set(curated: &[&str], ssot_extra: &Value) -> BTreeSet<String> {
    &names(curated) | &added(ssot_extra)
}

/// `ssot_extra` is `[security].taint_verbs`, Null when unset.
pub fn taint_verb_set(builtin: &[&str], ssot_extra: &Value) -> BTreeSet<String> {
    &names(builtin) | &added(ssot_extra)
}

/// Which high-privilege verbs are built in and which mios.toml added, for the cluster health report.
pub fn provenance(curated: &[&str], ssot_extra: &Value) -> Value {
    let (curated, ssot) = (names(curated), added(ssot_extra));
    json!({
        "total": (&curated | &ssot).len(),
        "curated": curated.len(),
        "ssot": ssot.len(),
        "ssot_only": &ssot - &curated,
        "curated_only": &curated - &ssot,
        "source": "curated_base + [security].firewall_high_privilege_verbs",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_only_adds_and_its_part_is_named() {
        for (built_in, extra, all) in [
            (
                &["powershell_run", "pc_type"][..],
                json!(["custom", " pc_type ", "", null, 7]),
                &["7", "custom", "pc_type", "powershell_run"][..],
            ),
            (&["pkg"], Value::Null, &["pkg"]),
            (&["web_search"], json!([]), &["web_search"]),
            (&["  a ", ""], json!(["b"]), &["a", "b"]),
        ] {
            for union in [high_privilege_set, taint_verb_set] {
                assert_eq!(Vec::from_iter(union(built_in, &extra)), all, "{extra}");
            }
        }
        assert_eq!(
            provenance(&["c", "b", "a"], &json!(["d", "c"])).to_string(),
            r#"{"total":4,"curated":3,"ssot":2,"ssot_only":["d"],"curated_only":["a","b"],"source":"curated_base + [security].firewall_high_privilege_verbs"}"#
        );
    }
}
