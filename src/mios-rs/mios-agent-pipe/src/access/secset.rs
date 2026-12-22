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
    fn configuration_only_adds() {
        let extra = json!(["custom", " pc_type ", "", null, 7]);
        let all = high_privilege_set(&["powershell_run", "pc_type"], &extra);
        assert_eq!(
            Vec::from_iter(all),
            ["7", "custom", "pc_type", "powershell_run"]
        );
        for nothing in [Value::Null, json!([])] {
            assert_eq!(
                Vec::from_iter(taint_verb_set(&["web_search"], &nothing)),
                ["web_search"]
            );
        }
    }

    #[test]
    fn provenance_tells_the_two_sources_apart() {
        assert_eq!(
            provenance(&["c", "b", "a"], &json!(["d", "c"])).to_string(),
            r#"{"total":4,"curated":3,"ssot":2,"ssot_only":["d"],"curated_only":["a","b"],"source":"curated_base + [security].firewall_high_privilege_verbs"}"#
        );
    }
}
