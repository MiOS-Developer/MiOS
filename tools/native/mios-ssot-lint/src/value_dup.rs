// AI-hint: Rust port of tools/drift-checks.py::check_no_duplicate_value_key -- one value, one name, ratcheted.
// AI-doc: usr/share/mios/reference/value-aliases.tsv (keep-distinct rows), value-dup-baseline.tsv (ratchet ledger)
// tools/native/mios-ssot-lint/src/value_dup.rs
//
// `mios-ssot-lint value-dup --env FILE --aliases TSV [--sources-json FILE] [--baseline TSV]`
// FILE holds `MIOS_X=value` lines (mios-env-snapshot output). Violation lines are the
// stable `[value-dup-drift] ...` strings the Python rule emitted, on stderr.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const EXEMPT_VALUES: [&str; 10] = [
    "", "true", "false", "0", "1", "80", "443", "8080", "53", "22",
];
const KEEP_DISTINCT_MIN_REASON: usize = 20;
const CAP: usize = 15;

/// A declaration identity: the SSOT key path when traced, else the underscore-free name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shape {
    Decl(String),
    Name(String),
}

pub struct Alias {
    pub canonical: String,
    pub alias: String,
    pub disposition: String,
    pub reason: String,
}

pub fn is_trivial(val: &str) -> bool {
    EXEMPT_VALUES.contains(&val) || !val.chars().any(|c| c.is_alphanumeric())
}

pub fn parse_env(text: &str) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for raw in text.lines() {
        let raw = raw.trim();
        if !raw.starts_with("MIOS_") {
            continue;
        }
        if let Some((k, v)) = raw.split_once('=') {
            env.insert(k.to_string(), v.to_string());
        }
    }
    env
}

pub fn parse_aliases(text: &str) -> Vec<Alias> {
    let mut rows = Vec::new();
    for raw in text.lines() {
        if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = raw.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let Some(disp) = parts[2].split_whitespace().next() else {
            continue;
        };
        let rest = parts[2..].join("\t");
        let reason = rest
            .split_once('#')
            .map(|(_, r)| r.trim().to_string())
            .unwrap_or_default();
        rows.push(Alias {
            canonical: parts[0].trim().to_string(),
            alias: parts[1].trim().to_string(),
            disposition: disp.to_string(),
            reason,
        });
    }
    rows
}

/// Extract the flat string map under the top-level `"sources"` key of the
/// `mios-resolver --emit=names` document. Std-only: scans string tokens.
pub fn parse_sources(json: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(at) = json.find("\"sources\"") else {
        return out;
    };
    let rest = &json[at + 9..];
    let Some(open) = rest.find('{') else {
        return out;
    };
    let mut chars = rest[open + 1..].chars();
    let mut toks: Vec<String> = Vec::new();
    while let Some(c) = chars.next() {
        match c {
            '}' => break,
            '"' => {
                let mut s = String::new();
                while let Some(d) = chars.next() {
                    match d {
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(e) => s.push(e),
                            None => break,
                        },
                        '"' => break,
                        _ => s.push(d),
                    }
                }
                toks.push(s);
            }
            _ => {}
        }
    }
    for pair in toks.chunks(2) {
        if let [k, v] = pair {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn shape(name: &str, sources: &BTreeMap<String, String>) -> Shape {
    match sources.get(name) {
        Some(p) => Shape::Decl(p.clone()),
        None => Shape::Name(name.replace('_', "")),
    }
}

fn rep(names: &BTreeSet<String>, sources: &BTreeMap<String, String>) -> String {
    if let Some(first) = names.iter().next() {
        if let Shape::Decl(path) = shape(first, sources) {
            let body: String = path
                .to_uppercase()
                .chars()
                .map(|c| {
                    if c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let canon = if body.starts_with("MIOS_") {
                body
            } else {
                format!("MIOS_{body}")
            };
            if names.contains(&canon) {
                return canon;
            }
        }
    }
    names.iter().next().cloned().unwrap_or_default()
}

pub struct Live {
    pub groups: BTreeMap<String, Vec<String>>,
    pub coincidental: usize,
}

pub fn live_groups(
    env: &BTreeMap<String, String>,
    sources: &BTreeMap<String, String>,
    aliases: &[Alias],
) -> Live {
    let mut by_value: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (k, v) in env {
        by_value.entry(v.as_str()).or_default().push(k.as_str());
    }
    let distinct: Vec<(&str, &str)> = aliases
        .iter()
        .filter(|r| {
            r.disposition == "keep-distinct" && r.reason.chars().count() >= KEEP_DISTINCT_MIN_REASON
        })
        .map(|r| (r.canonical.as_str(), r.alias.as_str()))
        .collect();
    let mut groups = BTreeMap::new();
    let mut coincidental = 0;
    for (val, keys) in by_value {
        if is_trivial(val) {
            continue;
        }
        let mut decls: BTreeMap<Shape, BTreeSet<String>> = BTreeMap::new();
        for k in keys {
            decls
                .entry(shape(k, sources))
                .or_default()
                .insert(k.to_string());
        }
        if decls.len() < 2 {
            continue;
        }
        let explained: BTreeSet<Shape> = distinct
            .iter()
            .filter(|(a, b)| {
                env.get(*a).map(String::as_str) == Some(val)
                    && env.get(*b).map(String::as_str) == Some(val)
                    && shape(a, sources) != shape(b, sources)
            })
            .map(|(_, b)| shape(b, sources))
            .collect();
        let residual: Vec<&BTreeSet<String>> = decls
            .iter()
            .filter(|(i, _)| !explained.contains(*i))
            .map(|(_, n)| n)
            .collect();
        if residual.len() > 1 {
            let mut reps: Vec<String> = residual.iter().map(|n| rep(n, sources)).collect();
            reps.sort();
            groups.insert(val.to_string(), reps);
        } else {
            coincidental += 1;
        }
    }
    Live {
        groups,
        coincidental,
    }
}

fn unesc(text: &str) -> String {
    let mut out = String::new();
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.peek() {
                Some('t') => {
                    out.push('\t');
                    it.next();
                }
                Some('r') => {
                    out.push('\r');
                    it.next();
                }
                Some('#') => {
                    out.push('#');
                    it.next();
                }
                Some('\\') => {
                    out.push('\\');
                    it.next();
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub struct Ledger {
    pub ceiling: Option<usize>,
    pub rows: BTreeMap<String, Vec<String>>,
}

pub fn parse_ledger(text: &str) -> Result<Ledger, String> {
    let mut ceiling = None;
    let mut rows = BTreeMap::new();
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        if let Some(rest) = raw.strip_prefix("#!ceiling\t") {
            ceiling = Some(
                rest.trim()
                    .parse::<usize>()
                    .map_err(|_| format!("ledger line {n}: malformed #!ceiling directive"))?,
            );
            continue;
        }
        if raw.trim().is_empty() || raw.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = raw.split('\t').collect();
        if parts.len() != 3 {
            return Err(format!(
                "ledger line {n}: expected 3 tab-separated fields, found {}",
                parts.len()
            ));
        }
        let declared = parts[1]
            .parse::<usize>()
            .map_err(|_| format!("ledger line {n}: key_count field is not an integer"))?;
        let mut keys: Vec<String> = parts[2]
            .split(',')
            .filter(|k| !k.is_empty())
            .map(String::from)
            .collect();
        if declared != keys.len() {
            return Err(format!(
                "ledger line {n}: key_count {declared} disagrees with the {} keys listed",
                keys.len()
            ));
        }
        keys.sort();
        rows.insert(unesc(parts[0]), keys);
    }
    Ok(Ledger { ceiling, rows })
}

fn emit(msg: &str) {
    eprintln!("    [value-dup-drift] {msg}");
}

/// Verdict lines (without prefix). Empty means pass. Without a ledger every live group is a violation.
pub fn verdict(
    live: &Live,
    ledger: Option<&Ledger>,
    sources: &BTreeMap<String, String>,
    nenv: usize,
) -> Vec<String> {
    let mut out = Vec::new();
    let empty = BTreeMap::new();
    let base = ledger.map(|l| &l.rows).unwrap_or(&empty);
    let new_groups: Vec<&String> = live
        .groups
        .keys()
        .filter(|v| !base.contains_key(*v))
        .collect();
    for val in new_groups.iter().take(CAP) {
        out.push(format!(
            "NEW duplicate-value group, not on the ratchet ledger: '{}' is declared by {} -- collapse it to one declaration, or, only if they are distinct facts, register the pair keep-distinct with its reason in value-aliases.tsv",
            val,
            live.groups[*val].join(", ")
        ));
    }
    if new_groups.len() > CAP {
        out.push(format!(
            "... and {} further new groups",
            new_groups.len() - CAP
        ));
    }
    let mut grown = Vec::new();
    let mut shrunk = Vec::new();
    for (val, keys) in &live.groups {
        let Some(had_keys) = base.get(val) else {
            continue;
        };
        let have: BTreeMap<Shape, &String> = keys.iter().map(|k| (shape(k, sources), k)).collect();
        let had: BTreeMap<Shape, &String> =
            had_keys.iter().map(|k| (shape(k, sources), k)).collect();
        let added: Vec<String> = have
            .iter()
            .filter(|(s, _)| !had.contains_key(*s))
            .map(|(_, k)| (*k).clone())
            .collect();
        let removed: Vec<String> = had
            .iter()
            .filter(|(s, _)| !have.contains_key(*s))
            .map(|(_, k)| (*k).clone())
            .collect();
        if !added.is_empty() {
            grown.push((val, added));
        }
        if !removed.is_empty() {
            shrunk.push((val, removed));
        }
    }
    for (val, added) in grown.iter().take(CAP) {
        out.push(format!(
            "group '{}' GREW: {} now also declare it",
            val,
            added.join(", ")
        ));
    }
    if grown.len() > CAP {
        out.push(format!(
            "... and {} further grown groups",
            grown.len() - CAP
        ));
    }
    let gone: Vec<&String> = base
        .keys()
        .filter(|v| !live.groups.contains_key(*v))
        .collect();
    for val in gone.iter().take(CAP) {
        out.push(format!(
            "ledger records a group for '{}' that no longer exists -- tighten the ledger",
            val
        ));
    }
    for (val, removed) in shrunk.iter().take(CAP) {
        out.push(format!(
            "group '{}' SHRANK: {} no longer resolve to it -- tighten the ledger",
            val,
            removed.join(", ")
        ));
    }
    if gone.len() + shrunk.len() > CAP {
        out.push(format!(
            "... and {} further stale ledger rows",
            gone.len() + shrunk.len() - CAP
        ));
    }
    if let Some(l) = ledger {
        let n = live.groups.len();
        match l.ceiling {
            None => out.push("ratchet ledger carries no #!ceiling directive -- a ratchet without a ceiling is not a ratchet".into()),
            Some(c) if n > c => out.push(format!("duplicate-value group count {n} EXCEEDS the ratchet ceiling {c} -- collapse the new duplicate instead of raising the ceiling")),
            Some(c) if n < c => out.push(format!("duplicate-value group count {n} is BELOW the ratchet ceiling {c} -- lower the ceiling to {n} so the progress is locked in")),
            _ => {}
        }
    }
    if !out.is_empty() {
        out.push(format!(
            "resolver emitted {nenv} MIOS_* keys forming {} non-exempt duplicate-value groups ({} more explained by keep-distinct rows)",
            live.groups.len(),
            live.coincidental
        ));
    }
    out
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

pub fn run(args: &[String]) -> i32 {
    let (Some(env_p), Some(al_p)) = (flag(args, "--env"), flag(args, "--aliases")) else {
        emit("usage: value-dup --env FILE --aliases TSV [--sources-json FILE] [--baseline TSV]");
        return 2;
    };
    let env_text = match fs::read_to_string(env_p) {
        Ok(t) => t,
        Err(e) => {
            emit(&format!("cannot read environment {env_p}: {e}"));
            return 1;
        }
    };
    let env = parse_env(&env_text);
    if env.is_empty() {
        emit("the resolver produced no environment, so this gate has no data");
        return 1;
    }
    let aliases = match fs::read_to_string(al_p) {
        Ok(t) => parse_aliases(&t),
        Err(_) => {
            emit(&format!("{al_p} is absent -- its keep-distinct rows are what tell a coincidence from a duplicate, so this gate cannot classify a single group"));
            return 1;
        }
    };
    let sources = match flag(args, "--sources-json") {
        Some(p) => match fs::read_to_string(p) {
            Ok(t) => parse_sources(&t),
            Err(e) => {
                emit(&format!("cannot tell aliases from duplicates: {e}"));
                return 1;
            }
        },
        None => BTreeMap::new(),
    };
    let ledger = match flag(args, "--baseline") {
        Some(p) => match fs::read_to_string(p)
            .map_err(|e| format!("ratchet ledger unreadable: {e}"))
            .and_then(|t| parse_ledger(&t))
        {
            Ok(l) => Some(l),
            Err(e) => {
                emit(&e);
                return 1;
            }
        },
        None => None,
    };
    let live = live_groups(&env, &sources, &aliases);
    let lines = verdict(&live, ledger.as_ref(), &sources, env.len());
    if !lines.is_empty() {
        for l in &lines {
            emit(l);
        }
        return 1;
    }
    println!(
        "{} groups at ceiling {}; {} coincidental groups explained by value-aliases.tsv keep-distinct rows",
        live.groups.len(),
        ledger.as_ref().and_then(|l| l.ceiling).unwrap_or(0),
        live.coincidental
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env2(a: &str, b: &str, v: &str) -> BTreeMap<String, String> {
        parse_env(&format!("{a}={v}\n{b}={v}\n"))
    }

    #[test]
    fn dup_is_live_and_keep_distinct_explains_it() {
        let env = env2("MIOS_AAA_PORT", "MIOS_BBB_PORT", "9123");
        let none = BTreeMap::new();
        assert_eq!(live_groups(&env, &none, &[]).groups.len(), 1);
        let al = parse_aliases("MIOS_AAA_PORT\tMIOS_BBB_PORT\tkeep-distinct\t# two unrelated listeners that happen to agree\n");
        let l = live_groups(&env, &none, &al);
        assert!(l.groups.is_empty());
        assert_eq!(l.coincidental, 1);
    }

    #[test]
    fn exempt_and_trivial_values_are_skipped() {
        assert!(is_trivial("80") && is_trivial("/") && !is_trivial("2"));
    }

    #[test]
    fn same_declaration_is_an_alias() {
        let env = env2("MIOS_X", "MIOS_Y", "val");
        let src = parse_sources("{\"sources\":{\"MIOS_X\":\"a.b\",\"MIOS_Y\":\"a.b\"}}");
        assert!(live_groups(&env, &src, &[]).groups.is_empty());
    }
}
