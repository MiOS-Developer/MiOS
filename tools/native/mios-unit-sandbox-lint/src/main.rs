// AI-hint: Static lint of every long-running [Service] unit against the [security.unit_sandbox] directive floor; exempt roster, documented deviations and the shrink-only baseline all come from the SSOT.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, tools/native/mios-unit-sandbox-lint/tests/cli.rs

#![forbid(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::ExitCode;

const SSOT: &str = "usr/share/mios/mios.toml";
const USAGE: &str = "usage: mios-unit-sandbox-lint [--root DIR] [--emit-baseline]\n";

fn strs(t: &toml::Value, key: &str) -> Vec<String> {
    t.get(key)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// `[Service]` directives of a unit; a repeated key keeps every value.
fn service_directives(text: &str) -> Option<BTreeMap<String, Vec<String>>> {
    let (mut in_service, mut seen) = (false, false);
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for raw in text.lines() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if l.starts_with('[') {
            in_service = l == "[Service]";
            seen |= in_service;
            continue;
        }
        if let (true, Some((k, v))) = (in_service, l.split_once('=')) {
            out.entry(k.trim().to_string())
                .or_default()
                .push(v.trim().to_string());
        }
    }
    seen.then_some(out)
}

/// The last assignment wins, as in systemd; an empty one resets the list.
fn effective<'a>(d: &'a BTreeMap<String, Vec<String>>, k: &str) -> Option<&'a str> {
    d.get(k)
        .and_then(|v| v.iter().rev().find(|s| !s.is_empty()))
        .map(String::as_str)
}

fn truthy(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "1" | "on")
}

/// Floor rules are `Key=value`; `CapabilityBoundingSet=bounded` means set and not ~-negated-empty. An
/// empty value is the tightest bound: systemd then keeps no capability at all.
fn missing(d: &BTreeMap<String, Vec<String>>, rules: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for rule in rules {
        let Some((k, want)) = rule.split_once('=') else {
            continue;
        };
        let none = want == "bounded"
            && d.get(k)
                .is_some_and(|v| v.last().is_some_and(String::is_empty));
        let got = effective(d, k).filter(|_| !none);
        let ok = match (want, got) {
            (_, None) => none,
            ("true", Some(g)) => truthy(g),
            ("bounded", Some(g)) => g != "~" && !g.eq_ignore_ascii_case("all"),
            (w, Some(g)) => g.split_whitespace().any(|t| t == w),
        };
        if !ok {
            out.push(rule.clone());
        }
    }
    out
}

fn run(root: &Path, emit: bool) -> Result<bool, String> {
    let text = fs::read_to_string(root.join(SSOT)).map_err(|e| format!("{SSOT}: {e}"))?;
    let doc: toml::Value = text.parse().map_err(|e| format!("{SSOT}: {e}"))?;
    let cfg = doc
        .get("security")
        .and_then(|s| s.get("unit_sandbox"))
        .ok_or("[security.unit_sandbox] is missing from the SSOT")?;
    let floor = strs(cfg, "floor");
    if floor.is_empty() {
        return Err(
            "[security.unit_sandbox].floor is empty -- a lint with no floor passes everything"
                .into(),
        );
    }
    let skip_types = strs(cfg, "skip_types");
    let baseline: BTreeSet<String> = strs(cfg, "baseline").into_iter().collect();
    let mut exempt: BTreeSet<String> = BTreeSet::new();
    if let Some(m) = cfg.get("exempt").and_then(|v| v.as_table()) {
        exempt.extend(m.keys().cloned());
    }
    // The sanctioned privileged roster is exempt by unit stem (mios-k3s.container -> mios-k3s.service).
    let roster = doc
        .get("security")
        .and_then(|s| s.get("privileged_quadlets"))
        .map(|t| strs(t, "root"))
        .unwrap_or_default();
    for r in roster {
        if let Some(stem) = r.strip_suffix(".container") {
            exempt.insert(format!("{stem}.service"));
        }
    }
    let mut below: BTreeSet<String> = BTreeSet::new();
    let mut detail: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for dir in strs(cfg, "dirs") {
        let rd = fs::read_dir(root.join(&dir)).map_err(|e| format!("{dir}: {e}"))?;
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".service") || exempt.contains(&name) {
                continue;
            }
            let body = fs::read_to_string(ent.path()).map_err(|e| format!("{name}: {e}"))?;
            let Some(d) = service_directives(&body) else {
                continue;
            };
            if effective(&d, "Type").is_some_and(|t| skip_types.iter().any(|s| s == t)) {
                continue;
            }
            let gaps = missing(&d, &floor);
            if !gaps.is_empty() {
                below.insert(name.clone());
                detail.insert(name, gaps);
            }
        }
    }
    if emit {
        for n in &below {
            println!("  \"{n}\",");
        }
        return Ok(true);
    }
    let mut ok = true;
    for n in below.difference(&baseline) {
        ok = false;
        eprintln!(
            "{n}: below the sandbox floor, missing {}",
            detail[n].join(", ")
        );
    }
    for n in baseline.difference(&below) {
        ok = false;
        eprintln!("{n}: now meets the floor or is gone -- remove it from [security.unit_sandbox].baseline (shrink-only)");
    }
    let max = cfg
        .get("max_baseline")
        .and_then(|v| v.as_integer())
        .unwrap_or(i64::MAX);
    if i64::try_from(baseline.len()).unwrap_or(i64::MAX) > max {
        ok = false;
        eprintln!(
            "[security.unit_sandbox].baseline has {} entries, above max_baseline = {max}",
            baseline.len()
        );
    }
    Ok(ok)
}

pub fn main() -> ExitCode {
    let (mut root, mut emit) = (".".to_string(), false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--root" => root = args.next().unwrap_or_default(),
            "--emit-baseline" => emit = true,
            _ => {
                eprint!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    match run(Path::new(&root), emit) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("mios-unit-sandbox-lint: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_misses_exactly_these_rules_of_the_floor() {
        let floor = [
            "NoNewPrivileges=true",
            "ProtectSystem=strict",
            "CapabilityBoundingSet=bounded",
        ]
        .map(String::from);
        let good = "[Service]\nNoNewPrivileges=yes\nProtectSystem=strict\nCapabilityBoundingSet=CAP_KILL\n";
        let rows: [(&str, String, &[&str]); 9] = [
            ("a unit on the floor", good.into(), &[]),
            (
                "a bare unit",
                "[Service]\nExecStart=/bin/true\n".into(),
                &[
                    "NoNewPrivileges=true",
                    "ProtectSystem=strict",
                    "CapabilityBoundingSet=bounded",
                ],
            ),
            (
                "a rule switched off again",
                format!("{good}NoNewPrivileges=no\n"),
                &["NoNewPrivileges=true"],
            ),
            ("no capability", good.replace("CAP_KILL", ""), &[]),
            (
                "capabilities taken away last",
                format!("{good}CapabilityBoundingSet=\n"),
                &[],
            ),
            (
                "every capability after none",
                format!("{good}CapabilityBoundingSet=\nCapabilityBoundingSet=~\n"),
                &["CapabilityBoundingSet=bounded"],
            ),
            (
                "every capability",
                good.replace("CAP_KILL", "~"),
                &["CapabilityBoundingSet=bounded"],
            ),
            (
                "a comment and another section do not count",
                good.replace("NoNew", "#NoNew") + "[Unit]\nNoNewPrivileges=true\n",
                &["NoNewPrivileges=true"],
            ),
            (
                "an empty value resets nothing",
                format!("{good}ProtectSystem=\n"),
                &[],
            ),
        ];
        for (name, unit, want) in rows {
            let read = service_directives(&unit);
            assert_eq!(
                read.map(|d| missing(&d, &floor)),
                Some(want.iter().map(|w| w.to_string()).collect()),
                "{name}"
            );
        }
        assert!(service_directives("[Timer]\nOnCalendar=daily\n").is_none());
    }
}
