// AI-hint: Checks that mios.toml is whole (length, syntax, required tables) and that every SSOT key shipped Python reads through _toml_section is declared or registered in [ssot_consumers].
// AI-related: usr/share/mios/mios.toml, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{self, at, repr, repr_list, Check, Ctx, SSOT};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const CHECKS: &[super::Named] = &[
    ("toml-integrity", toml_integrity),
    ("consumer-keys", |ctx| {
        consumer_keys(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const MIN_LINE_COUNT: usize = 9000;
const REQUIRED_TABLES: [&str; 7] = [
    "versions",
    "security",
    "units",
    "unit_projection",
    "docs",
    "legibility",
    "ports",
];

fn toml_integrity(ctx: &Ctx) -> Check {
    let root = ctx.root.display();
    let path = ctx.root.join(SSOT);
    if !path.is_file() {
        return Check::cannot_run(format!("VIOLATION: {SSOT} not found under {root}"));
    }
    let content = match support::text_lossy(&path) {
        Ok(body) => unix_newlines(&body),
        Err(e) => return Check::cannot_run(format!("{}: {e}", path.display())),
    };
    let lines = line_count(&content);
    let problem = if lines < MIN_LINE_COUNT {
        format!("line count ({lines}) is below minimum baseline ({MIN_LINE_COUNT})")
    } else {
        match parse(&content) {
            Err(e) => format!("failed TOML parsing: {e}"),
            Ok(ssot) => {
                let missing: Vec<_> = REQUIRED_TABLES
                    .into_iter()
                    .filter(|t| ssot.get(t).is_none())
                    .collect();
                if missing.is_empty() {
                    return Check::pass(format!(
                        "mios.toml integrity check passed (lines={lines})"
                    ));
                }
                format!(
                    "is missing required top-level tables: {}",
                    repr_list(&missing)
                )
            }
        }
    };
    Check::of(vec![format!("VIOLATION: {SSOT} {problem}")], "")
}

fn unix_newlines(body: &str) -> String {
    body.replace("\r\n", "\n").replace('\r', "\n")
}

/// `len(body.splitlines())`, which also ends a line at the rarer Unicode separators.
fn line_count(body: &str) -> usize {
    body.split_inclusive(|c| {
        matches!(
            c,
            '\n' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    })
    .count()
}

/// The toml crate skips a leading byte order mark and takes year 0 and second 60; the Python
/// readers of mios.toml reject all three.
fn parse(body: &str) -> Result<toml::Value, String> {
    if body.starts_with('\u{feff}') {
        return Err("Invalid statement (at line 1, column 1)".into());
    }
    let ssot = body
        .parse::<toml::Table>()
        .map(toml::Value::Table)
        .map_err(|e| {
            // One line, because the shell gate counts each line as a violation.
            let before = e.span().and_then(|s| body.get(..s.start)).unwrap_or("");
            let line = before.matches('\n').count() + 1;
            let column = before.chars().rev().take_while(|c| *c != '\n').count() + 1;
            let message = e.message().replace('\n', ", ");
            format!("{message} (at line {line}, column {column})")
        })?;
    match impossible_datetime(&ssot) {
        Some(d) => Err(format!("Invalid date or datetime {d}")),
        None => Ok(ssot),
    }
}

fn impossible_datetime(value: &toml::Value) -> Option<&toml::value::Datetime> {
    match value {
        toml::Value::Datetime(d) => (d.date.is_some_and(|d| d.year == 0)
            || d.time.is_some_and(|t| t.second > 59))
        .then_some(d),
        toml::Value::Array(items) => items.iter().find_map(impossible_datetime),
        toml::Value::Table(table) => table.iter().find_map(|(_, v)| impossible_datetime(v)),
        _ => None,
    }
}

fn consumer_keys(root: &Path) -> Result<Check, String> {
    let path = root.join(SSOT);
    let ssot = support::text(&path)
        .and_then(|body| parse(&body).map_err(|e| format!("{}: {e}", path.display())))
        .map_err(|e| format!("cannot read {e}"))?;
    let reads = consumer_reads(root)?;
    if reads.is_empty() {
        return Ok(Check::of(
            vec!["no _toml_section(...).get(...) reads found at all -- the gate would pass vacuously over an empty set".into()],
            "",
        ));
    }
    let Some(table) = ssot.get("ssot_consumers") else {
        return Ok(Check::of(
            vec!["[ssot_consumers] is absent -- nothing bounds how many config keys a consumer may read that the SSOT does not declare".into()],
            "",
        ));
    };
    let table = table
        .as_table()
        .ok_or("[ssot_consumers] is not a table, so there is no register to compare")?;

    let mut findings = Vec::new();
    let register: Vec<String> = match table.get("unresolved") {
        None => {
            findings.push("[ssot_consumers] declares no `unresolved` key -- an implied empty register is indistinguishable from a forgotten one".into());
            Vec::new()
        }
        Some(list) => list
            .as_array()
            .ok_or("[ssot_consumers].unresolved is not a list, so there is no register to compare")?
            .iter()
            .map(|v| v.as_str().map_or_else(|| repr(v), |s| s.trim().to_owned()))
            .filter(|s| !s.is_empty())
            .collect(),
    };
    let mut registered = BTreeSet::new();
    let twice: BTreeSet<&str> = register
        .iter()
        .map(String::as_str)
        .filter(|pair| !registered.insert(*pair))
        .collect();
    if !twice.is_empty() {
        let twice: Vec<_> = twice.into_iter().collect();
        findings.push(format!(
            "[ssot_consumers].unresolved lists a pair twice: {}",
            twice.join(", ")
        ));
    }
    if !register.is_sorted() {
        findings.push("[ssot_consumers].unresolved is not sorted -- an unsorted register hides an addition inside a reordering".into());
    }

    let unresolved = |pair: &str| at(&ssot, pair).is_none();
    for (pair, sites) in &reads {
        if !unresolved(pair) || registered.contains(pair.as_str()) {
            continue;
        }
        let site = sites.first().map_or("", String::as_str);
        let key = pair.rsplit('.').next().unwrap_or(pair);
        let mut elsewhere = Vec::new();
        declarations(&ssot, key, "", &mut elsewhere);
        elsewhere.sort();
        findings.push(if elsewhere.is_empty() {
            format!("{pair} is read at {site} and is declared NOWHERE in the SSOT")
        } else {
            format!(
                "{pair} is read at {site} but the SSOT declares that key at {} -- the consumer takes its compiled default and nobody is told",
                elsewhere.join("/")
            )
        });
    }

    let table_of = |pair: &str| pair.rsplit_once('.').map_or(pair, |(t, _)| t).to_owned();
    let read_tables: BTreeSet<String> = reads.keys().map(|pair| table_of(pair)).collect();
    for pair in &registered {
        if reads.contains_key(*pair) && unresolved(pair) {
            continue;
        }
        findings.push(if read_tables.contains(&table_of(pair)) {
            format!("[ssot_consumers].unresolved names '{pair}', which resolves now -- drop it from the register; the register only shrinks")
        } else {
            format!("[ssot_consumers].unresolved names '{pair}', which no shipped consumer reads -- drop it")
        });
    }

    let held = register.len();
    // A TOML boolean is an int to Python.
    let ceiling = at(&ssot, "ssot_consumers.max_unresolved")
        .and_then(|v| v.as_integer().or_else(|| v.as_bool().map(i64::from)));
    let Some(ceiling) = ceiling else {
        findings.push("[ssot_consumers].max_unresolved is unset -- without a ceiling the register absorbs new breakage as fast as it appears".into());
        return Ok(Check::of(findings, ""));
    };
    match (held as i64).cmp(&ceiling) {
        std::cmp::Ordering::Greater => findings.push(format!("[ssot_consumers].unresolved holds {held} entries, over the ratchet ceiling max_unresolved = {ceiling}. The ceiling only comes DOWN")),
        std::cmp::Ordering::Less => findings.push(format!("[ssot_consumers].unresolved holds {held} entries but max_unresolved is still {ceiling} -- lower it to {held} so the ground gained is held")),
        std::cmp::Ordering::Equal => {}
    }
    Ok(Check::of(
        findings,
        format!(
            "{} consumer read(s) of {} distinct SSOT key(s); {held} unresolved and registered (ceiling {ceiling}).",
            reads.values().map(BTreeSet::len).sum::<usize>(),
            reads.len()
        ),
    ))
}

/// `table.key` -> the `file:line` sites reading it, over shipped Python. Tests are left out: they
/// may read a key they stub themselves.
fn consumer_reads(root: &Path) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    // `_toml_section("x").get("y"` and `(_toml_section("x") or {}).get("y"`.
    let read = Regex::new(
        r#"_toml_section\(\s*["']([a-z0-9_.]+)["']\s*\)(?:\s*or\s*\{\}\s*\))?\s*\.get\(\s*["']([a-z0-9_]+)["']"#,
    )
    .map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    python_files(&root.join("usr"), &mut files)?;
    let mut reads: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in files {
        let body = match support::text_lossy(&path) {
            Ok(body) => unix_newlines(&body),
            // A link whose target only exists on a deployed host.
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        for m in read.captures_iter(&body) {
            let start = m.get(0).map_or(0, |all| all.start());
            let line = body[..start].matches('\n').count() + 1;
            reads
                .entry(format!("{}.{}", &m[1], &m[2]))
                .or_default()
                .insert(format!("{}:{line}", support::under(&path, root)));
        }
    }
    Ok(reads)
}

/// Not `support::walk`: it passes over directories (vendored, target, nested checkouts) whose
/// Python ships too.
fn python_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !path.is_symlink() && name != "__pycache__" && !name.starts_with(".venv") {
                python_files(&path, out)?;
            }
        } else if name.ends_with(".py") && !name.starts_with("test_") {
            out.push(path);
        }
    }
    Ok(())
}

/// Every dotted path below `value` that declares `key`.
fn declarations(value: &toml::Value, key: &str, prefix: &str, out: &mut Vec<String>) {
    for (k, v) in value.as_table().into_iter().flatten() {
        let path = format!("{prefix}{k}");
        declarations(v, key, &format!("{path}."), out);
        if k == key {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The findings, the reason it could not run or the clean summary, over a tree holding `ssot`
    /// (none when empty) and one consumer, usr/a.py.
    fn outcome(check: usize, ssot: &str, python: &str) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // Neither a test nor a cache is a consumer.
        let skipped = "_toml_section('no').get('such')\n";
        for (file, body) in [
            (SSOT, ssot),
            ("usr/a.py", python),
            ("usr/test_a.py", skipped),
            ("usr/__pycache__/a.py", skipped),
        ] {
            if !body.is_empty() {
                std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
                std::fs::write(root.join(file), body).unwrap();
            }
        }
        let check = CHECKS[check].1(&Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        });
        let lines = match check.cannot_run {
            Some(why) => vec![format!("cannot run: {why}")],
            None if check.findings.is_empty() => vec![format!("clean: {}", check.summary)],
            None => check.findings,
        };
        let root = root.to_string_lossy();
        lines.iter().map(|l| l.replace(&*root, "ROOT")).collect()
    }

    #[test]
    fn mios_toml_and_its_consumers_are_judged() {
        // A `head` line, the required tables but the last `without`, and enough lines.
        let whole = |head: &str, without: usize| {
            let tables = &REQUIRED_TABLES[..REQUIRED_TABLES.len() - without];
            let tables: String = tables.iter().map(|t| format!("[{t}]\n")).collect();
            head.to_owned() + &tables + &"#\n".repeat(MIN_LINE_COUNT)
        };
        let reads = "x = (_toml_section(\"offline\") or {}).get(\"provider\")\n_toml_section('ai').get(\n    'tiers')\n";
        let two = "_toml_section('ai').get('a')\n_toml_section('ai').get('b')\n";
        let held = |rest: &str| {
            format!(
                "[offline]\nprovider = 1\n[ssot_consumers]\nunresolved = ['ai.a', 'ai.b']\n{rest}"
            )
        };
        let rows: [(&str, usize, String, &str, &[&str]); 25] = [
            ("a whole file", 0, whole("", 0), "", &["clean: mios.toml integrity check passed (lines=9007)"]),
            ("a truncated file", 0, "[versions]\r\na = 1\r\n".into(), "", &[
                "VIOLATION: usr/share/mios/mios.toml line count (2) is below minimum baseline (9000)",
            ]),
            ("a lost table", 0, whole("", 1), "", &[
                "VIOLATION: usr/share/mios/mios.toml is missing required top-level tables: ['ports']",
            ]),
            ("a syntax error on one line", 0, whole("[ports\n", 0), "", &[
                "VIOLATION: usr/share/mios/mios.toml failed TOML parsing: invalid table header, expected `.`, `]` (at line 1, column 7)",
            ]),
            ("a byte order mark", 0, whole("\u{feff}", 0), "", &[
                "VIOLATION: usr/share/mios/mios.toml failed TOML parsing: Invalid statement (at line 1, column 1)",
            ]),
            ("the first year", 0, whole("q = 0001-01-01\n", 0), "", &["clean: mios.toml integrity check passed (lines=9008)"]),
            ("the last second", 0, whole("q = 10:59:59\n", 0), "", &["clean: mios.toml integrity check passed (lines=9008)"]),
            ("year 0", 0, whole("q = 0000-01-01\n", 0), "", &[
                "VIOLATION: usr/share/mios/mios.toml failed TOML parsing: Invalid date or datetime 0000-01-01",
            ]),
            ("second 60", 0, whole("q = 10:59:60\n", 0), "", &[
                "VIOLATION: usr/share/mios/mios.toml failed TOML parsing: Invalid date or datetime 10:59:60",
            ]),
            ("second 60, nested", 0, whole("q = [{ a = 2026-06-30T23:59:60Z }]\n", 0), "", &[
                "VIOLATION: usr/share/mios/mios.toml failed TOML parsing: Invalid date or datetime 2026-06-30T23:59:60Z",
            ]),
            ("no file", 0, String::new(), "", &["cannot run: VIOLATION: usr/share/mios/mios.toml not found under ROOT"]),
            ("no file for the consumers", 1, String::new(), reads, &[
                "cannot run: cannot read ROOT/usr/share/mios/mios.toml: No such file or directory (os error 2)",
            ]),
            ("a syntax error under the consumers", 1, "\u{feff}".into(), reads, &[
                "cannot run: cannot read ROOT/usr/share/mios/mios.toml: Invalid statement (at line 1, column 1)",
            ]),
            ("both spellings, declared or registered", 1,
             "[offline]\nprovider = 1\n[ssot_consumers]\nunresolved = ['ai.tiers']\nmax_unresolved = 1\n".into(), reads, &[
                "clean: 2 consumer read(s) of 2 distinct SSOT key(s); 1 unresolved and registered (ceiling 1).",
            ]),
            ("every read declared", 1,
             "[offline]\nprovider = 1\n[ai]\ntiers = 1\n[ssot_consumers]\nunresolved = []\nmax_unresolved = 0\n".into(), reads, &[
                "clean: 2 consumer read(s) of 2 distinct SSOT key(s); 0 unresolved and registered (ceiling 0).",
            ]),
            ("undeclared reads and a stale register", 1,
             "[ai]\n[b.c]\nprovider = 1\n[ssot_consumers]\nunresolved = ['ghost.key', 'ai.old', 'ai.old']\nmax_unresolved = 9\n".into(), reads, &[
                "[ssot_consumers].unresolved lists a pair twice: ai.old",
                "[ssot_consumers].unresolved is not sorted -- an unsorted register hides an addition inside a reordering",
                "ai.tiers is read at usr/a.py:2 and is declared NOWHERE in the SSOT",
                "offline.provider is read at usr/a.py:1 but the SSOT declares that key at b.c.provider -- the consumer takes its compiled default and nobody is told",
                "[ssot_consumers].unresolved names 'ai.old', which resolves now -- drop it from the register; the register only shrinks",
                "[ssot_consumers].unresolved names 'ghost.key', which no shipped consumer reads -- drop it",
                "[ssot_consumers].unresolved holds 3 entries but max_unresolved is still 9 -- lower it to 3 so the ground gained is held",
            ]),
            ("a registered pair that is declared again", 1,
             "[ai]\na = 1\n[ssot_consumers]\nunresolved = ['ai.a', 'ai.b']\nmax_unresolved = 2\n".into(), two, &[
                "[ssot_consumers].unresolved names 'ai.a', which resolves now -- drop it from the register; the register only shrinks",
            ]),
            ("a register over its ceiling", 1, held("max_unresolved = 1\n"), two, &[
                "[ssot_consumers].unresolved holds 2 entries, over the ratchet ceiling max_unresolved = 1. The ceiling only comes DOWN",
            ]),
            ("a ceiling left high", 1, held("max_unresolved = 9\n"), two, &[
                "[ssot_consumers].unresolved holds 2 entries but max_unresolved is still 9 -- lower it to 2 so the ground gained is held",
            ]),
            ("no ceiling", 1, held(""), two, &[
                "[ssot_consumers].max_unresolved is unset -- without a ceiling the register absorbs new breakage as fast as it appears",
            ]),
            ("no register list", 1, "[ai]\na = 1\nb = 1\n[ssot_consumers]\nmax_unresolved = 0\n".into(), two, &[
                "[ssot_consumers] declares no `unresolved` key -- an implied empty register is indistinguishable from a forgotten one",
            ]),
            ("no register table", 1, "[ai]\n".into(), two, &[
                "[ssot_consumers] is absent -- nothing bounds how many config keys a consumer may read that the SSOT does not declare",
            ]),
            ("a register that is no table", 1, "ssot_consumers = 1\n".into(), two, &[
                "cannot run: [ssot_consumers] is not a table, so there is no register to compare",
            ]),
            ("a register that is no list", 1, "[ssot_consumers]\nunresolved = 1\n".into(), two, &[
                "cannot run: [ssot_consumers].unresolved is not a list, so there is no register to compare",
            ]),
            ("no consumer but a test and a cache", 1, held("max_unresolved = 2\n"), "print('nothing to see')\n", &[
                "no _toml_section(...).get(...) reads found at all -- the gate would pass vacuously over an empty set",
            ]),
        ];
        let mut wrong = Vec::new();
        for (name, check, ssot, python, want) in rows {
            let got = outcome(check, &ssot, python);
            if got != want {
                wrong.push(format!("{name}: got {got:#?}, want {want:#?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// That every shipped read is declared or registered is what running the check reports; this is
    /// what it does not ask.
    #[test]
    fn the_shipped_security_controls_are_in_their_own_table() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let ssot = support::ssot(&root).unwrap();
        let mut wrong = Vec::new();
        let whole = toml_integrity(&Ctx {
            root: root.clone(),
            args: Vec::new(),
        });
        if !whole.findings.is_empty() || whole.cannot_run.is_some() {
            wrong.push(format!("mios.toml is not whole: {whole:?}"));
        }
        // A header opened above these once moved them all into its table, and each reader fell back
        // to its compiled default.
        for key in [
            "api_require_auth",
            "api_caller_keys_path",
            "principal_bind_mode",
            "rule_of_two_mode",
            "quarantine_mode",
            "firewall_high_privilege_verbs",
            "taint_verbs",
            "text_view_taint_prefixes",
            "internal_tld_suffixes",
            "allowlist_hosts",
            "provenance_taint",
        ] {
            if ssot["security"].get(key).is_none() {
                wrong.push(format!("[security] lost {key}"));
            }
        }
        let allowlist = ssot["security"]["nohc_allowlist"].as_table().unwrap();
        let allowlist: BTreeSet<_> = allowlist.keys().map(String::as_str).collect();
        let own = ["exempt_files", "exempt_patterns", "loopback_port_keys"];
        if allowlist != BTreeSet::from(own) {
            wrong.push(format!("[security.nohc_allowlist] holds {allowlist:?}"));
        }
        let registered = support::strings(&ssot, "ssot_consumers.unresolved").len();
        let ceiling = &ssot["ssot_consumers"]["max_unresolved"];
        if ceiling.as_integer() != Some(registered as i64) {
            wrong.push(format!(
                "max_unresolved is {ceiling} with {registered} registered"
            ));
        }
        if registered >= consumer_reads(&root).unwrap().len() {
            wrong.push("every read is registered, so nothing is asserted".into());
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
