// AI-hint: Asserts every shared svc: name in [tailscale.services] declares one availability mode in [tailscale.availability], that the records its mode needs exist, and that the pending list is exactly the names whose mode is not delivered yet.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, docs/design/doc-k3s-fleet-conversion.md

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
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// The record of `table` that belongs to `name`: the one whose `name_key` field holds the
/// name, or, when the mode names no such field, the one keyed by the name.
fn record<'a>(
    ssot: &'a Value,
    table: &str,
    name: &str,
    name_key: Option<&str>,
) -> Option<(&'a str, &'a Value)> {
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
fn judge(
    ssot: &Value,
    name: &str,
    service: &Value,
    mode_name: &str,
    mode: &Value,
    out: &mut Vec<String>,
) -> bool {
    let name_key = text(mode, "name_key");
    let mut found = None;
    if let Some(table) = text(mode, "record") {
        found = record(ssot, table, name, name_key);
        if found.is_none() {
            out.push(format!(
                "svc:{name} is {mode_name} but has no [{table}] record"
            ));
        }
    }
    if let Some(table) = text(mode, "no_record") {
        if let Some((key, _)) = record(ssot, table, name, name_key) {
            out.push(format!(
                "svc:{name} is {mode_name} but [{table}.{key}] is a record for it"
            ));
        }
    }
    if let (Some((key, rec)), Some(field), Some(floor_path), Some(table)) = (
        found,
        text(mode, "replicas_key"),
        text(mode, "replicas_above"),
        text(mode, "record"),
    ) {
        match (rec.get(field).and_then(Value::as_integer), at(ssot, floor_path).and_then(Value::as_integer)) {
            (Some(have), Some(floor)) if have > floor => {}
            (have, Some(floor)) => out.push(format!(
                "svc:{name} is {mode_name} but [{table}.{key}].{field} = {} is not above {floor_path} = {floor}",
                have.map_or_else(|| "unset".to_string(), |n| n.to_string())
            )),
            (_, None) => out.push(format!("{floor_path} is not a number, so svc:{name} has no replica floor")),
        }
    }
    // Half a floor is no floor: the pair is read together, so a lone key would check nothing.
    if mode.get("replicas_key").is_some() != mode.get("replicas_above").is_some() {
        out.push(format!(
            "[{TABLE}.modes].{mode_name} sets only one of replicas_key and replicas_above, so svc:{name} has no replica floor"
        ));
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
        Some(t) => t
            .iter()
            .filter(|(_, v)| v.is_table())
            .map(|(k, v)| (k.as_str(), v))
            .collect(),
        None => return cannot_run(format!("[{SHARED}] is not a table")),
    };
    if shared.is_empty() {
        return cannot_run(format!(
            "[{SHARED}] holds no shared name -- nothing to check is not a pass"
        ));
    }
    let Some(table) = at(&ssot, TABLE) else {
        return cannot_run(format!("[{TABLE}] is not set"));
    };
    let (Some(names), Some(modes)) = (
        table.get("names").and_then(Value::as_table),
        table.get("modes").and_then(Value::as_table),
    ) else {
        return cannot_run(format!(
            "[{TABLE}.names] and [{TABLE}.modes] must both be tables"
        ));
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
            findings.push(format!(
                "svc:{name} declares no availability mode in [{TABLE}.names]"
            ));
            continue;
        };
        let Some(mode) = modes.get(mode_name) else {
            findings.push(format!(
                "svc:{name} names the mode {mode_name}, which [{TABLE}.modes] does not define"
            ));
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
            findings.push(format!(
                "pending entry {entry} is no longer needed: it is not a [{SHARED}] name"
            ));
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

    /// One declaration per shared name, the records its mode needs, and a pending
    /// list that is exactly the undelivered names.
    #[test]
    fn every_shared_name_is_judged_by_its_mode() {
        type Want = Result<&'static [&'static str], &'static str>;
        type Row = (&'static str, &'static [(&'static str, &'static str)], Want);
        const STATELESS: (&str, &str) = (
            "[tailscale.services.web]\ndata = \"per-host\"",
            "[tailscale.services.web]\ndata = \"stateless\"",
        );
        let rows: &[Row] = &[
            ("the base tree is clean", &[], Ok(&[])),
            ("a name with no mode", &[("desk = \"each\"\n", "")],
                Ok(&["svc:desk declares no availability mode in [tailscale.availability.names]"])),
            ("a name with an undefined mode", &[("desk = \"each\"", "desk = \"other\"")],
                Ok(&["svc:desk names the mode other, which [tailscale.availability.modes] does not define"])),
            ("a replicated name with no workload record", &[("front = \"web\"", "front = \"x\"")],
                Ok(&["svc:web is many but has no [work] record"])),
            ("replicas at the floor", &[("replicas = 2", "replicas = 1")],
                Ok(&["svc:web is many but [work.w1].replicas = 1 is not above floor.min = 1"])),
            ("the floor raised to the replicas", &[("min = 1", "min = 2")],
                Ok(&["svc:web is many but [work.w1].replicas = 2 is not above floor.min = 2"])),
            ("replicas unset", &[("replicas = 2\n", "")],
                Ok(&["svc:web is many but [work.w1].replicas = unset is not above floor.min = 1"])),
            ("a floor that is not a number", &[("min = 1", "min = \"1\"")],
                Ok(&["floor.min is not a number, so svc:web has no replica floor"])),
            ("a mode with half a floor", &[("replicas_above = \"floor.min\"\n", "")],
                Ok(&["[tailscale.availability.modes].many sets only one of replicas_key and replicas_above, so svc:web has no replica floor"])),
            ("a pinned name with no stateful record", &[("[state.git]", "[state.other]")],
                Ok(&["svc:git is pin but has no [state] record"])),
            ("a per-host name with a workload record", &[("front = \"web\"", "front = \"desk\"")], Ok(&[
                "svc:web is many but has no [work] record", "svc:desk is each but [work.w1] is a record for it",
            ])),
            ("a delivered name still pending", &[("[\"web\", \"git\"]", "[\"web\", \"git\", \"desk\"]")],
                Ok(&["pending entry desk is no longer needed: svc:desk is delivered as each -- remove it from [tailscale.availability].pending"])),
            ("an undelivered name not pending", &[("[\"web\", \"git\"]", "[\"web\"]")],
                Ok(&["svc:git is declared pin but [tailscale.services.git].data = \"per-host\" does not deliver it, and it is not in [tailscale.availability].pending"])),
            ("a pending name that is not shared", &[("[\"web\", \"git\"]", "[\"web\", \"git\", \"gone\"]")],
                Ok(&["pending entry gone is no longer needed: it is not a [tailscale.services] name"])),
            ("a pending name listed twice", &[("[\"web\", \"git\"]", "[\"web\", \"git\", \"web\"]")],
                Ok(&["pending entry web is listed twice"])),
            ("the data choice and a record that renders deliver a name", &[STATELESS, ("image = \"\"", "image = \"x\"")],
                Ok(&["pending entry web is no longer needed: svc:web is delivered as many -- remove it from [tailscale.availability].pending"])),
            ("the data choice alone does not", &[STATELESS], Ok(&[])),
            ("a mode for a name that is not shared", &[("desk = \"each\"", "desk = \"each\"\nghost = \"each\"")],
                Ok(&["[tailscale.availability.names].ghost is not a [tailscale.services] name"])),
            ("no availability table", &[("[tailscale.availability", "[tailscale.elsewhere")], Err("[tailscale.availability] is not set")),
            ("no names table", &[("[tailscale.availability.names]", "[elsewhere]")], Err("must both be tables")),
            ("no mode declared", &[
                ("[tailscale.availability.modes.", "[elsewhere."), ("[floor]", "[tailscale.availability.modes]\n[floor]"),
            ], Err("declares no mode")),
            ("no shared name", &[("[tailscale.services.", "[elsewhere.")], Err("holds no shared name")),
            ("no shared table", &[("[tailscale.services", "[elsewhere")], Err("[tailscale.services] is not a table")),
            ("an SSOT that does not parse", &[("[floor]", "[floor")], Err("did not parse")),
            ("no SSOT", &[(BASE, "")], Err("could not be read")),
        ];
        let mut failed = Vec::new();
        for (name, edits, want) in rows {
            let mut text = BASE.to_string();
            for (from, to) in *edits {
                assert!(text.contains(from), "{name}: the plant changed nothing");
                text = text.replace(from, to);
            }
            let d = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(d.path().join("usr/share/mios")).unwrap();
            if !text.is_empty() {
                std::fs::write(d.path().join(SSOT), text).unwrap();
            }
            let mut r = check(d.path());
            r.findings.sort();
            let good = match want {
                Ok(findings) => {
                    let mut findings = findings.to_vec();
                    findings.sort_unstable();
                    r.could_not_run.is_none()
                        && r.findings == findings
                        && r.ok == findings.is_empty()
                }
                Err(why) => !r.ok && r.could_not_run.as_ref().is_some_and(|w| w.contains(why)),
            };
            if !good
                || (edits.is_empty() && !r.summary.contains("1 delivered, 2 pending (git, web)"))
            {
                failed.push(format!(
                    "{name}: want {want:?}, got {:?} {:?} {}",
                    r.could_not_run, r.findings, r.summary
                ));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
