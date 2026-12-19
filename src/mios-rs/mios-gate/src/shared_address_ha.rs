// AI-hint: Asserts every shared svc: name in [tailscale.services] declares one availability mode in [tailscale.availability], that the records its mode needs exist, and that the pending list is exactly the names whose mode is not delivered yet.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, tests/drift-gate-negatives.sh, tests/test-shared-address-ha-coverage.py, docs/design/doc-k3s-fleet-conversion.md

use crate::Report;
use std::collections::BTreeSet;
use std::path::Path;
use toml::Value;

const CHECK: &str = "shared-address-ha";
const SSOT: &str = "usr/share/mios/mios.toml";
/// The shared names: one sub-table per svc: name. `DATA` is its failover choice.
const SHARED: &str = "tailscale.services";
const DATA: &str = "data";
/// This check's own table: `names` (name -> mode), `modes` (what a mode needs) and `pending`.
const TABLE: &str = "tailscale.availability";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

fn at<'a>(root: &'a Value, dotted: &str) -> Option<&'a Value> {
    dotted.split('.').try_fold(root, |acc, key| acc.get(key))
}

fn text<'a>(table: &'a Value, key: &str) -> Option<&'a str> {
    table.get(key).and_then(Value::as_str)
}

fn words(table: &Value, key: &str) -> Vec<String> {
    table
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default()
}

/// The record of `table` that belongs to `name`: the one whose `name_key` field holds the
/// name, or, when the mode names no such field, the one keyed by the name.
fn record<'a>(ssot: &'a Value, table: &str, name: &str, name_key: Option<&str>) -> Option<(&'a str, &'a Value)> {
    let records = at(ssot, table)?.as_table()?;
    records
        .iter()
        .filter(|(_, v)| v.is_table())
        .find(|(key, v)| match name_key {
            Some(field) => text(v, field) == Some(name),
            None => key.as_str() == name,
        })
        .map(|(key, v)| (key.as_str(), v))
}

/// The findings for one name in its mode, and whether the mode is delivered for it.
fn judge(ssot: &Value, name: &str, service: &Value, mode_name: &str, mode: &Value, out: &mut Vec<String>) -> bool {
    let name_key = text(mode, "name_key");
    let mut found = None;
    if let Some(table) = text(mode, "record") {
        found = record(ssot, table, name, name_key);
        if found.is_none() {
            out.push(format!("svc:{name} is {mode_name} but has no [{table}] record"));
        }
    }
    if let Some(table) = text(mode, "no_record") {
        if let Some((key, _)) = record(ssot, table, name, name_key) {
            out.push(format!("svc:{name} is {mode_name} but [{table}.{key}] is a record for it"));
        }
    }
    if let (Some((key, rec)), Some(field), Some(floor_path), Some(table)) =
        (found, text(mode, "replicas_key"), text(mode, "replicas_above"), text(mode, "record"))
    {
        match (rec.get(field).and_then(Value::as_integer), at(ssot, floor_path).and_then(Value::as_integer)) {
            (Some(have), Some(floor)) if have > floor => {}
            (have, Some(floor)) => out.push(format!(
                "svc:{name} is {mode_name} but [{table}.{key}].{field} = {} is not above {floor_path} = {floor}",
                have.map_or_else(|| "unset".to_string(), |n| n.to_string())
            )),
            (_, None) => out.push(format!("{floor_path} is not a number, so svc:{name} has no replica floor")),
        }
    }
    let data = text(service, DATA).unwrap_or("");
    words(mode, "delivered_data").iter().any(|d| d == data)
        && words(mode, "delivered_record_keys").iter().all(|field| {
            found.is_some_and(|(_, rec)| text(rec, field).is_some_and(|v| !v.is_empty()))
        })
}

pub fn check(root: &Path) -> Report {
    let Ok(raw) = std::fs::read_to_string(root.join(SSOT)) else {
        return cannot_run(format!("{SSOT} could not be read"));
    };
    let Ok(ssot) = raw.parse::<Value>() else {
        return cannot_run(format!("{SSOT} did not parse"));
    };
    let shared: Vec<(&str, &Value)> = match at(&ssot, SHARED).and_then(Value::as_table) {
        Some(t) => t.iter().filter(|(_, v)| v.is_table()).map(|(k, v)| (k.as_str(), v)).collect(),
        None => return cannot_run(format!("[{SHARED}] is not a table")),
    };
    if shared.is_empty() {
        return cannot_run(format!("[{SHARED}] holds no shared name -- nothing to check is not a pass"));
    }
    let Some(table) = at(&ssot, TABLE) else {
        return cannot_run(format!("[{TABLE}] is not set"));
    };
    let (Some(names), Some(modes)) = (
        table.get("names").and_then(Value::as_table),
        table.get("modes").and_then(Value::as_table),
    ) else {
        return cannot_run(format!("[{TABLE}.names] and [{TABLE}.modes] must both be tables"));
    };
    if modes.is_empty() {
        return cannot_run(format!("[{TABLE}.modes] declares no mode"));
    }
    let pending = words(table, "pending");

    let mut findings = Vec::new();
    let mut undelivered = BTreeSet::new();
    let mut delivered = 0usize;
    for (name, service) in &shared {
        let Some(mode_name) = names.get(*name).and_then(Value::as_str) else {
            findings.push(format!("svc:{name} declares no availability mode in [{TABLE}.names]"));
            continue;
        };
        let Some(mode) = modes.get(mode_name) else {
            findings.push(format!("svc:{name} names the mode {mode_name}, which [{TABLE}.modes] does not define"));
            continue;
        };
        if judge(&ssot, name, service, mode_name, mode, &mut findings) {
            delivered += 1;
            if pending.iter().any(|p| p == name) {
                findings.push(format!(
                    "pending entry {name} is no longer needed: svc:{name} is delivered as {mode_name} -- remove it from [{TABLE}].pending"
                ));
            }
        } else {
            undelivered.insert(*name);
            if !pending.iter().any(|p| p == name) {
                findings.push(format!(
                    "svc:{name} is declared {mode_name} but [{SHARED}.{name}].{DATA} = {:?} does not deliver it, and it is not in [{TABLE}].pending",
                    text(service, DATA).unwrap_or("")
                ));
            }
        }
    }
    for name in names.keys() {
        if !shared.iter().any(|(s, _)| s == name) {
            findings.push(format!("[{TABLE}.names].{name} is not a [{SHARED}] name"));
        }
    }
    let mut seen = BTreeSet::new();
    for entry in &pending {
        if !seen.insert(entry) {
            findings.push(format!("pending entry {entry} is listed twice"));
        } else if !shared.iter().any(|(s, _)| s == entry) {
            findings.push(format!("pending entry {entry} is no longer needed: it is not a [{SHARED}] name"));
        }
    }

    Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{} shared names each declare an availability mode: {delivered} delivered, {} pending ({})",
            shared.len(),
            undelivered.len(),
            undelivered.into_iter().collect::<Vec<_>>().join(", ")
        ),
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[floor]
min = 1
[tailscale.services]
enabled = true
[tailscale.services.web]
data = "per-host"
[tailscale.services.git]
data = "per-host"
[tailscale.services.desk]
data = "per-host"
[work.w1]
front = "web"
replicas = 2
image = ""
[state.git]
data = "pin"
[tailscale.availability]
pending = ["web", "git"]
[tailscale.availability.names]
web = "many"
git = "pin"
desk = "each"
[tailscale.availability.modes.many]
record = "work"
name_key = "front"
replicas_key = "replicas"
replicas_above = "floor.min"
delivered_data = ["stateless"]
delivered_record_keys = ["image"]
[tailscale.availability.modes.pin]
record = "state"
delivered_data = ["pinned"]
[tailscale.availability.modes.each]
no_record = "work"
name_key = "front"
delivered_data = ["per-host"]
"#;

    fn run(edit: impl Fn(&str) -> String) -> Report {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("usr/share/mios")).unwrap();
        std::fs::write(d.path().join(SSOT), edit(BASE)).unwrap();
        check(d.path())
    }

    fn fails_naming(edit: impl Fn(&str) -> String, words: &[&str]) {
        let r = run(edit);
        assert!(!r.ok && r.could_not_run.is_none(), "{:?}", r.findings);
        assert!(
            r.findings.iter().any(|f| words.iter().all(|w| f.contains(w))),
            "{words:?} not in {:?}",
            r.findings
        );
    }

    #[test]
    fn the_base_tree_is_clean() {
        let r = run(|s| s.to_string());
        assert!(r.ok, "{:?} {:?}", r.findings, r.could_not_run);
        assert!(r.summary.contains("1 delivered, 2 pending (git, web)"), "{}", r.summary);
    }

    #[test]
    fn a_name_with_no_mode_fails() {
        fails_naming(|s| s.replace("desk = \"each\"\n", ""), &["svc:desk", "no availability mode"]);
        fails_naming(|s| s.replace("desk = \"each\"", "desk = \"other\""), &["svc:desk", "other"]);
    }

    #[test]
    fn a_replicated_name_needs_a_record_above_the_floor() {
        fails_naming(|s| s.replace("front = \"web\"", "front = \"x\""), &["svc:web", "no [work] record"]);
        fails_naming(|s| s.replace("replicas = 2", "replicas = 1"), &["svc:web", "[work.w1].replicas = 1", "floor.min = 1"]);
        fails_naming(|s| s.replace("min = 1", "min = 2"), &["svc:web", "not above"]);
    }

    #[test]
    fn a_pinned_name_needs_a_stateful_record() {
        fails_naming(|s| s.replace("[state.git]", "[state.other]"), &["svc:git", "no [state] record"]);
    }

    #[test]
    fn a_per_host_name_may_not_have_a_workload_record() {
        fails_naming(|s| s.replace("front = \"web\"", "front = \"desk\""), &["svc:desk", "[work.w1] is a record for it"]);
    }

    #[test]
    fn the_pending_list_is_exactly_the_undelivered_names() {
        fails_naming(|s| s.replace("[\"web\", \"git\"]", "[\"web\", \"git\", \"desk\"]"), &["pending entry desk", "no longer needed"]);
        fails_naming(|s| s.replace("[\"web\", \"git\"]", "[\"web\"]"), &["svc:git", "not in [tailscale.availability].pending"]);
        fails_naming(|s| s.replace("[\"web\", \"git\"]", "[\"web\", \"git\", \"gone\"]"), &["pending entry gone", "not a [tailscale.services] name"]);
        // Delivered: the data choice matches and the record renders, so the entry must go.
        let delivered = |s: &str| {
            s.replace("[tailscale.services.web]\ndata = \"per-host\"", "[tailscale.services.web]\ndata = \"stateless\"")
                .replace("image = \"\"", "image = \"x\"")
        };
        fails_naming(delivered, &["pending entry web", "delivered as many"]);
        // The data choice alone does not deliver a name whose record does not render.
        assert!(run(|s| s.replace("[tailscale.services.web]\ndata = \"per-host\"", "[tailscale.services.web]\ndata = \"stateless\"")).ok);
    }

    #[test]
    fn a_mode_for_a_name_that_is_not_shared_fails() {
        fails_naming(|s| s.replace("desk = \"each\"", "desk = \"each\"\nghost = \"each\""), &["names].ghost", "not a [tailscale.services] name"]);
    }

    #[test]
    fn a_missing_table_cannot_pass() {
        let cut = |s: &str| s.split("[tailscale.availability]").next().unwrap().to_string();
        assert!(run(cut).could_not_run.is_some());
        assert!(run(|_| "[tailscale.services]\nenabled = true\n".to_string()).could_not_run.is_some());
    }
}
