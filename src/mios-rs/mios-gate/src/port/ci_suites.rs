// AI-hint: Resolves the [ci] suite registry for the runners and fails when a tracked suite is neither registered in a tier nor exempted.
// AI-related: usr/share/mios/mios.toml, tests/run-suites.sh, automation/98-drift-checks.sh
use super::support::{
    at, repr, repr_list, repr_str, ssot, strings, text, text_lossy, tracked, Check, Ctx,
};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[("ci-suites", check)];
pub const TOOLS: &[super::Tool] = &[("ci-suites.py", tool)];

/// Scanned for coverage: whatever a runner could be expected to execute, so a dead suite has to be
/// declared dead. The two fitness-function stages are named because dropping one from its tier
/// would otherwise stop the whole drift gate unnoticed.
const SCANNED: [&str; 7] = [
    "tests/test-*.sh",
    "tests/test-*.py",
    "tests/*.sh",
    "tests/**/*.sh",
    "automation/lint-*.sh",
    "automation/97-*.sh",
    "automation/98-*.sh",
];
/// What a person calls a test, in whatever directory, so none hides outside SCANNED.
const TEST_NAME: &str =
    r"(?:^|/)(?:test[-_][^/]*\.(?:py|sh|ps1|ts|js|cjs|mjs)|[^/]*\.test\.(?:ts|js|cjs|mjs|py))$";
const GITHUB_CI: &str = ".github/workflows/mios-ci.yml";
const FORGEJO_CI: &str = ".forgejo/workflows/build-mios.yml";
const WORKFLOW_DIR: &str = ".github/workflows";
/// Every part of this crate runs with the Rust tests, so it can own a fixture helper as a tier's suite can.
const RUST_TESTS: &str = "src/mios-rs/mios-tests/src/";
const DEV_CONTAINERFILE: &str = ".devcontainer/Containerfile";
const DEV_INSTALL: &str = concat!(
    r"\b(?:dnf5?|microdnf|yum|apt-get|apt|apk|zypper|rpm-ostree|flatpak)\s+(?:-\S+\s+)*",
    r"(?:install|in|reinstall|upgrade|update|groupinstall|add)\b",
    r"|\brpm\s+-[A-Za-z]*[iUF]",
    r"|\bpip[0-9.]*\s+install\b|-m\s+pip\s+install\b|\b(?:pipx|uv\s+tool|uv\s+pip)\s+install\b",
    r"|\b(?:npm|pnpm|yarn|bun)\s+(?:install|i|ci|add)\b",
    r"|\brustup(?:-init)?\b|\bcargo\s+(?:install|build)\b",
    r"|\b(?:curl|wget)\b|\bgit\s+clone\b",
    r"|\bmios-mcp-server\b|\b[0-9]{2}-[a-z0-9-]+\.sh\b"
);
const FEDORA_OPTIONS: [&str; 4] = [
    "--dnf-repos",
    "--dnf-options",
    "--dnf-packages",
    "--fedora-image",
];
const NO_REGISTRY: &str = "mios.toml has no [ci] table -- the suite registry is the only thing that keeps the publishers running the same set";
const USAGE: &str = "usage: ci-suites.py --tier <name> | --matrix | --check | --python-packages | --dnf-repos | --dnf-options | --dnf-packages | --fedora-image | --tag-plan [YYYYMMDD] | --tool-skips | --suite-timeout | --require-cpus <allocation> | --require-host-cpus";

type Res<T> = Result<T, String>;

/// What the program prints and returns.
#[derive(Default)]
struct Reply {
    code: i32,
    out: Option<String>,
    err: Option<String>,
}

impl Reply {
    fn ok(out: impl Into<String>) -> Reply {
        Reply {
            out: Some(out.into()),
            ..Reply::default()
        }
    }
    fn fail(code: i32, err: impl Into<String>) -> Reply {
        Reply {
            code,
            err: Some(err.into()),
            ..Reply::default()
        }
    }
}

fn rx(pattern: &str) -> Res<Regex> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.is_empty(),
        Value::Integer(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::Boolean(b) => *b,
        Value::Array(a) => !a.is_empty(),
        Value::Table(t) => !t.is_empty(),
        Value::Datetime(_) => true,
    }
}

/// The value at `key` unless it is absent, empty or zero.
pub(super) fn set<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
    table.get(key).filter(|v| truthy(v))
}

/// The table at `key`; empty when unset, an error when it is something else.
fn sub(table: &Table, key: &str) -> Res<Table> {
    match set(table, key) {
        None => Ok(Table::new()),
        Some(Value::Table(t)) => Ok(t.clone()),
        Some(_) => Err(format!("{key} must be a table")),
    }
}

fn words(value: &Value, name: &str) -> Res<Vec<String>> {
    let list = value.as_array();
    list.and_then(|a| a.iter().map(|v| v.as_str().map(str::to_owned)).collect())
        .ok_or_else(|| format!("{name} must be a list of strings"))
}

/// The strings at `key`; empty when unset.
fn list(table: &Table, key: &str) -> Res<Vec<String>> {
    set(table, key).map_or(Ok(Vec::new()), |v| words(v, key))
}

fn string(table: &Table, key: &str, default: &str) -> Res<String> {
    let value = table.get(key).map_or(Some(default), Value::as_str);
    let value = value.ok_or_else(|| format!("{key} must be a string"))?;
    Ok(value.to_owned())
}

/// A value as it reads inside a message.
fn show(value: &Value) -> String {
    value.as_str().map_or_else(|| repr(value), str::to_owned)
}

fn show_repr(value: Option<&Value>) -> String {
    value.map_or_else(|| "None".to_owned(), repr)
}

fn blank(value: Option<&Value>) -> bool {
    value.is_none_or(|v| show(v).trim().is_empty())
}

fn count(value: &Value, name: &str) -> Res<i64> {
    match value {
        Value::Integer(i) => Some(*i),
        Value::Boolean(b) => Some(i64::from(*b)),
        Value::Float(f) => Some(*f as i64),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .ok_or_else(|| format!("[ci].{name} must be an integer"))
}

fn positive(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_integer).filter(|n| *n > 0)
}

fn sorted(table: &Table) -> BTreeMap<&String, &Value> {
    table.iter().collect()
}

fn unique(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    items
        .into_iter()
        .filter(|i| seen.insert(i.clone()))
        .collect()
}

fn unquoted(text: &str) -> &str {
    text.trim_matches(['\'', '"'])
}

/// The file names of a directory, sorted; none when it is not a directory.
fn file_names(dir: &Path) -> Res<Vec<String>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(dir).and_then(Iterator::collect::<Result<Vec<_>, _>>);
    let entries = entries.map_err(|e| format!("{}: {e}", dir.display()))?;
    let names = entries.iter().map(std::fs::DirEntry::file_name);
    let mut names: Vec<_> = names.map(|n| n.to_string_lossy().into_owned()).collect();
    names.sort();
    Ok(names)
}

// ---- The registry ----

fn tiers(ci: &Table) -> Res<Vec<(String, Vec<String>)>> {
    let tiers = sub(ci, "tiers")?;
    let named = tiers.iter().map(|(tier, paths)| {
        let paths = words(paths, &format!("[ci.tiers].{tier}"))?;
        Ok((tier.clone(), paths))
    });
    named.collect()
}

struct Glob {
    name: String,
    dir: String,
    pattern: String,
    tier: Option<String>,
    skip: Vec<String>,
    skip_reasoned: bool,
    members: Vec<String>,
}

/// `fnmatchcase`, in which a run of stars is one star.
fn matcher(pattern: &str) -> Res<glob::Pattern> {
    let mut plain = pattern.to_owned();
    while plain.contains("**") {
        plain = plain.replace("**", "*");
    }
    glob::Pattern::new(&plain).map_err(|e| format!("[ci.globs] glob {pattern}: {e}"))
}

fn globs(root: &Path, ci: &Table) -> Res<Vec<Glob>> {
    let mut out = Vec::new();
    for (name, spec) in sub(ci, "globs")? {
        let spec = spec
            .as_table()
            .ok_or_else(|| format!("[ci.globs.{name}] must be a table"))?;
        let dir = string(spec, "dir", "")?;
        let pattern = string(spec, "glob", "*")?;
        let skip = list(spec, "skip")?;
        let wanted = matcher(&pattern)?;
        let files = file_names(&root.join(&dir))?.into_iter();
        out.push(Glob {
            members: files
                .filter(|f| wanted.matches(f) && !skip.contains(f))
                .map(|f| format!("{dir}/{f}"))
                .collect(),
            tier: match spec.get("tier") {
                None => None,
                Some(_) => Some(string(spec, "tier", "")?),
            },
            skip_reasoned: set(spec, "skip_reason").is_some_and(|r| !blank(Some(r))),
            name,
            dir,
            pattern,
            skip,
        });
    }
    Ok(out)
}

struct Registry {
    tiers: Vec<(String, Vec<String>)>,
    globs: Vec<Glob>,
    /// Every listed suite and glob member, with the tier that runs it.
    suites: BTreeMap<String, String>,
}

fn registry(root: &Path, ci: &Table) -> Res<Registry> {
    let (tiers, globs) = (tiers(ci)?, globs(root, ci)?);
    let mut suites = BTreeMap::new();
    for (tier, paths) in &tiers {
        suites.extend(paths.iter().map(|p| (p.clone(), tier.clone())));
    }
    for glob in &globs {
        let tier = glob.tier.as_deref().unwrap_or("unit");
        suites.extend(glob.members.iter().map(|p| (p.clone(), tier.to_owned())));
    }
    Ok(Registry {
        tiers,
        globs,
        suites,
    })
}

fn list_tier(root: &Path, ci: &Table, tier: &str) -> Res<Reply> {
    let reg = registry(root, ci)?;
    let known = reg.tiers.iter().any(|(t, _)| t == tier)
        || reg.globs.iter().any(|g| g.tier.as_deref() == Some(tier));
    if !known {
        return Ok(Reply::fail(2, format!("unknown tier: {tier}")));
    }
    let suites = reg.suites.iter().filter(|(_, t)| *t == tier);
    let lines = suites.map(|(path, _)| {
        let python = path.ends_with(".py");
        format!("{}\t{path}", if python { "python3" } else { "bash" })
    });
    let lines: Vec<_> = lines.collect();
    Ok(Reply {
        out: (!lines.is_empty()).then(|| lines.join("\n")),
        ..Reply::default()
    })
}

fn matrix_violations(ci: &Table) -> Res<Vec<String>> {
    let matrix = sub(ci, "tier_matrix")?;
    let tiers = sub(ci, "tiers")?;
    let Some(order) = set(&matrix, "order").and_then(Value::as_array) else {
        return Ok(vec![
            "[ci.tier_matrix].order is absent: no tier matrix".into()
        ]);
    };
    let mut out = Vec::new();
    let named: BTreeSet<_> = order.iter().map(show).collect();
    let mut known: Vec<_> = tiers.keys().cloned().collect();
    known.sort();
    let texts = order.iter().all(Value::is_str);
    if !texts || named.len() != order.len() || !named.iter().eq(&known) {
        out.push(format!(
            "[ci.tier_matrix].order {} must name each [ci.tiers] tier {} once",
            repr(&Value::Array(order.clone())),
            repr_list(&known)
        ));
    }
    let minutes = matrix.get("timeout_minutes");
    for tier in order {
        let limit = tier.as_str().and_then(|tier| minutes?.get(tier));
        if positive(limit).is_none() {
            out.push(format!(
                "[ci.tier_matrix].timeout_minutes.{} is not a positive integer: ci suite timeout",
                show(tier)
            ));
        }
    }
    Ok(out)
}

fn matrix(ci: &Table) -> Res<Reply> {
    let bad = matrix_violations(ci)?;
    if !bad.is_empty() {
        return Ok(Reply::fail(1, bad.join("\n")));
    }
    let ci = Value::Table(ci.clone());
    let rows: Vec<_> = strings(&ci, "tier_matrix.order")
        .into_iter()
        .map(|tier| {
            let minutes = at(&ci, "tier_matrix.timeout_minutes").and_then(|m| m.get(&tier));
            format!(
                "{{\"tier\":{},\"timeout_minutes\":{}}}",
                serde_json::Value::from(tier),
                show_repr(minutes)
            )
        })
        .collect();
    Ok(Reply::ok(format!("{{\"include\":[{}]}}", rows.join(","))))
}

// ---- Coverage ----

fn glob_violations(root: &Path, reg: &Registry) -> Res<Vec<String>> {
    let mut out = Vec::new();
    let mut globs: Vec<_> = reg.globs.iter().collect();
    globs.sort_by_key(|g| &g.name);
    for g in globs {
        let (name, dir, pattern) = (&g.name, &g.dir, &g.pattern);
        if !root.join(dir).is_dir() {
            out.push(format!("[ci.globs.{name}] dir '{dir}' is not a directory -- a renamed dir registers zero suites and says nothing"));
        } else if g.members.is_empty() {
            out.push(format!("[ci.globs.{name}] '{dir}/{pattern}' matches no file -- an empty glob removes every suite it used to supply without moving a count anything watches"));
        }
        if !g.skip.is_empty() && !g.skip_reasoned {
            out.push(format!(
                "[ci.globs.{name}] skips {} suite(s) with no skip_reason -- a skip is an exemption",
                g.skip.len()
            ));
        }
        let wanted = matcher(pattern)?;
        for file in &g.skip {
            if !(wanted.matches(file) && root.join(dir).join(file).is_file()) {
                out.push(format!("[ci.globs.{name}] skip '{file}' names no {dir}/{pattern} file -- a stale skip would silently exempt the next suite given that name"));
            }
        }
    }
    Ok(out)
}

/// A runner is exempt from the tiers because it executes them; one that never reads the registry
/// is a suite parked out of reach of both the tiers and the exemption ratchet.
fn runner_violations(root: &Path, runners: &BTreeSet<String>) -> Res<Vec<String>> {
    let mut out = Vec::new();
    for path in runners {
        let full = root.join(path);
        if !full.is_file() {
            out.push(format!("[ci].runners lists {path}, which does not exist"));
        } else if !text_lossy(&full)
            .map_err(|e| format!("{path}: {e}"))?
            .contains("ci-suites.py")
        {
            out.push(format!("[ci].runners {path} never reads the suite registry, so it is not a harness -- a suite listed here runs nowhere and never touches [ci].max_exempt_suites"));
        }
    }
    Ok(out)
}

/// Every tier or glob that claims a path; exactly one is the contract.
fn claims(reg: &Registry) -> BTreeMap<&String, Vec<String>> {
    let mut claims: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (tier, paths) in &reg.tiers {
        for path in paths.iter().collect::<BTreeSet<_>>() {
            let who = format!("[ci.tiers].{tier}");
            claims.entry(path).or_default().push(who);
        }
    }
    for glob in &reg.globs {
        for path in &glob.members {
            let who = format!("[ci.globs.{}]", glob.name);
            claims.entry(path).or_default().push(who);
        }
    }
    claims
}

fn violations(root: &Path, ssot: &Table, ci: &Table, reg: &Registry) -> Res<Vec<String>> {
    let mut out = matrix_violations(ci)?;
    let suites = &reg.suites;
    let exempt = sub(ci, "exempt")?;

    for (path, tier) in suites {
        if !root.join(path).is_file() {
            out.push(format!(
                "[ci.tiers].{tier} lists {path}, which does not exist"
            ));
        }
    }
    let mut listed = BTreeMap::new();
    for (tier, paths) in &reg.tiers {
        for path in paths {
            if let Some(first) = listed.insert(path, tier) {
                out.push(format!("{path} is registered in both {first} and {tier}"));
            }
        }
    }
    out.extend(glob_violations(root, reg)?);
    let runners: BTreeSet<_> = list(ci, "runners")?.into_iter().collect();
    out.extend(runner_violations(root, &runners)?);

    // Helpers take arguments from a registered suite. Their namespace is restricted and a live
    // owner required so this cannot become an exemption for new suites.
    let helpers = sub(ci, "fixture_helpers")?;
    for (path, owner) in sorted(&helpers) {
        let name = Path::new(path).file_name().unwrap_or_default();
        let name = name.to_string_lossy();
        if !path.starts_with("tests/fixtures/")
            || path.split('/').any(|part| part == "..")
            || name.starts_with("test-")
            || name.starts_with("test_")
        {
            out.push(format!(
                "[ci.fixture_helpers] {path} is not a fixture helper"
            ));
        }
        if !root.join(path).is_file() {
            out.push(format!("[ci.fixture_helpers] {path} does not exist"));
        }
        let runs = |owner: &str| {
            suites.contains_key(owner)
                || owner.starts_with(RUST_TESTS)
                    && owner.ends_with(".rs")
                    && root.join(owner).is_file()
        };
        if !owner.as_str().is_some_and(runs) {
            out.push(format!(
                "[ci.fixture_helpers] {path} owner {} runs in no tier",
                show(owner)
            ));
        }
        if suites.contains_key(path) || exempt.contains_key(path) || runners.contains(path) {
            out.push(format!(
                "[ci.fixture_helpers] {path} has conflicting classifications"
            ));
        }
    }

    let accounted = |path: &String| {
        suites.contains_key(path)
            || exempt.contains_key(path)
            || runners.contains(path)
            || helpers.contains_key(path)
    };
    let scanned: BTreeSet<_> = match tracked(root, &SCANNED) {
        Ok(paths) => paths.into_iter().collect(),
        Err(e) => {
            out.push(format!("cannot enumerate tracked suites: {e}"));
            BTreeSet::new()
        }
    };
    for path in scanned.iter().filter(|p| !accounted(p)) {
        out.push(format!(
            "{path} is tracked but runs in no tier and is not exempt"
        ));
    }
    for (path, who) in claims(reg) {
        if who.len() > 1 {
            out.push(format!(
                "{path} is claimed by {} tiers/globs ({}) -- it must be claimed exactly once",
                who.len(),
                who.join(", ")
            ));
        }
    }

    let unclaimed = sub(ci, "unclaimed")?;
    let test_name = rx(TEST_NAME)?;
    let outside: BTreeSet<_> = match tracked(root, &[]) {
        Ok(paths) => paths
            .into_iter()
            .filter(|p| test_name.is_match(p) && !scanned.contains(p))
            .filter(|p| !p.starts_with("tests/fixtures/"))
            .collect(),
        Err(e) => {
            out.push(format!("cannot enumerate test files: {e}"));
            BTreeSet::new()
        }
    };
    for path in &outside {
        let excused = unclaimed.contains_key(path);
        if accounted(path) && excused {
            out.push(format!(
                "[ci.unclaimed] {path} is now claimed; remove the entry"
            ));
        } else if !accounted(path) && !excused {
            out.push(format!("{path} is a tracked test file that no tier or glob claims and is not in [ci.exempt] or [ci.unclaimed]"));
        }
    }
    for (path, reason) in sorted(&unclaimed) {
        if !outside.contains(path) {
            out.push(format!(
                "[ci.unclaimed] {path} is not a tracked test file outside the scan; stale entry"
            ));
        }
        if blank(Some(reason)) {
            out.push(format!("[ci.unclaimed] {path} carries no reason"));
        }
    }
    match ci.get("max_unclaimed_suites") {
        None => out.push(
            "[ci] has no max_unclaimed_suites -- an absent ceiling is a broken ratchet".into(),
        ),
        Some(cap) if unclaimed.len() as i64 > count(cap, "max_unclaimed_suites")? => {
            out.push(format!(
                "unclaimed test files {} > ceiling {}",
                unclaimed.len(),
                show(cap)
            ));
        }
        Some(_) => {}
    }

    let owner = rx(r"\btask_\d+\b")?;
    for (path, reason) in sorted(&exempt) {
        if blank(Some(reason)) {
            out.push(format!("[ci.exempt] {path} carries no reason"));
        } else if !owner.is_match(&show(reason)) {
            out.push(format!("[ci.exempt] {path} names no owning task_NNNN -- an exemption is temporary, so its reason must name the task that returns it to a tier or retires it"));
        }
        if let Some(tier) = suites.get(path) {
            out.push(format!("{path} is both exempt and registered in {tier}"));
        }
    }
    out.extend(publisher_violations(root, &reg.tiers)?);

    let skips = sub(ci, "tool_skips")?;
    for (path, reason) in sorted(&skips) {
        if !suites.contains_key(path) {
            out.push(format!(
                "[ci.tool_skips] {path} runs in no tier -- only a registered suite may skip"
            ));
        }
        if blank(Some(reason)) {
            out.push(format!("[ci.tool_skips] {path} names no missing tool"));
        }
    }
    let zero = Value::Integer(0);
    let cap = set(ci, "max_tool_skips").unwrap_or(&zero);
    if skips.len() as i64 > count(cap, "max_tool_skips")? {
        out.push(format!(
            "tool-skipping suites {} > ceiling {}",
            skips.len(),
            show(cap)
        ));
    }

    out.extend(fedora_violations(root, ssot, ci)?);
    out.extend(devcontainer_check(root, ssot)?);
    if positive(ci.get("suite_timeout_s")).is_none() {
        out.push("[ci].suite_timeout_s must be a positive integer -- without it one hung suite wedges the whole tier".into());
    }
    out.extend(job_timeout_violations(root, ci)?);
    match ci.get("max_exempt_suites") {
        None => out.push("[ci] has no max_exempt_suites -- an absent ceiling is a broken ratchet, not an open one".into()),
        Some(cap) if exempt.len() as i64 > count(cap, "max_exempt_suites")? => {
            out.push(format!("exempt suites {} > ceiling {}", exempt.len(), show(cap)));
        }
        Some(_) => {}
    }
    Ok(out)
}

/// The findings, and the summary a clean run prints.
fn coverage(root: &Path, ssot: &Table, ci: &Table) -> Res<(Vec<String>, String)> {
    let reg = registry(root, ci)?;
    let found = violations(root, ssot, ci, &reg)?;
    let running: BTreeSet<_> = reg.suites.values().collect();
    let summary = format!(
        "{} suite(s) registered across {} tier(s); {}/{} exempt",
        reg.suites.len(),
        running.len(),
        sub(ci, "exempt")?.len(),
        ci.get("max_exempt_suites").map_or_else(String::new, show)
    );
    Ok((found, summary))
}

fn load(root: &Path) -> Res<(Table, Table)> {
    let ssot = ssot(root).map_err(|e| format!("mios.toml unreadable: {e}"))?;
    let ssot = ssot.as_table().cloned().unwrap_or_default();
    let ci = sub(&ssot, "ci")?;
    Ok((ssot, ci))
}

fn check(ctx: &Ctx) -> Check {
    let outcome = load(&ctx.root).and_then(|(ssot, ci)| {
        if ci.is_empty() {
            return Ok((vec![NO_REGISTRY.to_owned()], String::new()));
        }
        coverage(&ctx.root, &ssot, &ci)
    });
    match outcome {
        Ok((findings, summary)) => Check::of(findings, summary),
        Err(e) => Check::cannot_run(e),
    }
}

// ---- Publishers ----

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The shell commands a workflow executes. Comments and steps switched off outright do not count;
/// any other `if:` expression is taken as live.
fn live_run_commands(body: &str) -> Vec<&str> {
    const DISABLED: [&str; 5] = [
        "false",
        "'false'",
        "\"false\"",
        "${{ false }}",
        "${{false}}",
    ];
    fn command(line: &str) -> &str {
        line.split(" #").next().unwrap_or_default().trim()
    }
    fn key(line: &str) -> &str {
        let line = line.trim();
        line.strip_prefix("- ").map_or(line, str::trim_start)
    }
    let off = |line: &&str| {
        let condition = key(line).strip_prefix("if:");
        condition.is_some_and(|c| DISABLED.contains(&c.trim()))
    };

    let mut steps: Vec<Vec<&str>> = Vec::new();
    let mut open = None;
    for line in body.lines().filter(|l| !l.trim().is_empty()) {
        if line.trim_start().starts_with('-') {
            open = Some(indent(line));
            steps.push(vec![line]);
        } else if open.is_some_and(|at| indent(line) > at) {
            if let Some(step) = steps.last_mut() {
                step.push(line);
            }
        } else {
            open = None;
        }
    }

    let mut commands = Vec::new();
    for step in steps.iter().filter(|step| !step.iter().any(off)) {
        let mut block = None;
        for line in step {
            if block.is_some_and(|at| indent(line) > at) {
                if !line.trim_start().starts_with('#') {
                    commands.push(command(line));
                }
                continue;
            }
            block = None;
            if let Some(value) = key(line).strip_prefix("run:").map(str::trim) {
                if value.starts_with(['|', '>']) {
                    block = Some(indent(line));
                } else {
                    commands.push(command(value));
                }
            }
        }
    }
    commands
}

fn publisher_violations(root: &Path, tiers: &[(String, Vec<String>)]) -> Res<Vec<String>> {
    let invoke = rx(r"run-suites\.sh\s+(\S+)")?;
    let tiers: BTreeSet<_> = tiers.iter().map(|(tier, _)| tier.as_str()).collect();
    let mut out = Vec::new();
    for workflow in [GITHUB_CI, FORGEJO_CI] {
        let full = root.join(workflow);
        if !full.is_file() {
            out.push(format!(
                "{workflow} is missing -- both publishers must run the tiers"
            ));
            continue;
        }
        let body = text_lossy(&full).map_err(|e| format!("{workflow}: {e}"))?;
        let commands = live_run_commands(&body);
        if commands.is_empty() {
            out.push(format!("{workflow} has no live 'run:' step at all -- parity is read off executed commands, not off the file's text"));
        }
        let ran: BTreeSet<_> = commands
            .iter()
            .flat_map(|c| invoke.captures_iter(c))
            .filter_map(|m| m.get(1).map(|tier| unquoted(tier.as_str())))
            .collect();
        for tier in tiers.difference(&ran) {
            out.push(format!("{workflow} never runs the '{tier}' tier"));
        }
    }
    Ok(out)
}

/// `{job: {key: value}}` for the direct keys of every job under `jobs:`. Line-based: a job is a
/// two-space key and its own keys sit at four, so a step's timeout-minutes never counts for it.
fn workflow_jobs(body: &str) -> Res<BTreeMap<String, BTreeMap<String, String>>> {
    let jobs_key = rx(r"^jobs:[ \t]*(?:#.*)?$")?;
    let job = rx(r"^  ([A-Za-z0-9_-]+):[ \t]*(?:#.*)?$")?;
    let job_key = rx(r"^    ([A-Za-z0-9_-]+):[ \t]*(.*?)[ \t]*(?:#.*)?$")?;
    let mut jobs: BTreeMap<String, BTreeMap<_, _>> = BTreeMap::new();
    let (mut current, mut inside) = (None, false);
    for line in body.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') {
            (inside, current) = (jobs_key.is_match(line), None);
        } else if !inside {
            continue;
        } else if let Some(m) = job.captures(line) {
            jobs.entry(m[1].to_owned()).or_default();
            current = Some(m[1].to_owned());
        } else if let (Some(m), Some(name)) = (job_key.captures(line), &current) {
            let value = unquoted(&m[2]).to_owned();
            jobs.entry(name.clone())
                .or_default()
                .insert(m[1].to_owned(), value);
        }
    }
    Ok(jobs)
}

/// Every workflow job carries timeout-minutes equal to [ci.job_timeout_minutes]. A job that calls a
/// reusable workflow cannot take the key; the called workflow's own jobs carry it.
fn job_timeout_violations(root: &Path, ci: &Table) -> Res<Vec<String>> {
    let table = set(ci, "job_timeout_minutes").and_then(Value::as_table);
    let Some(table) = table else {
        return Ok(vec!["[ci.job_timeout_minutes] is missing -- every workflow job needs a timeout from the SSOT, not GitHub's 360-minute default".into()]);
    };
    let mut out = Vec::new();
    for (job, value) in sorted(table) {
        if positive(Some(value)).is_none() {
            out.push(format!(
                "[ci.job_timeout_minutes].{job} must be a positive integer"
            ));
        }
    }
    let smoke = sub(ci, "smoke")?;
    let build = smoke
        .get("build_timeout_minutes")
        .and_then(Value::as_integer);
    let job = table.get("smoke-test").and_then(Value::as_integer);
    if let (Some(build), Some(job)) = (build, job) {
        if job <= build {
            out.push(format!("[ci.job_timeout_minutes].smoke-test must exceed [ci.smoke].build_timeout_minutes ({build}) so the cache store steps still run after the build step stops"));
        }
    }
    let mut stale: BTreeSet<_> = table.keys().cloned().collect();
    for file in file_names(&root.join(WORKFLOW_DIR))? {
        if !file.ends_with(".yml") && !file.ends_with(".yaml") {
            continue;
        }
        let workflow = format!("{WORKFLOW_DIR}/{file}");
        let body = text_lossy(&root.join(&workflow)).map_err(|e| format!("{workflow}: {e}"))?;
        let jobs = workflow_jobs(&body)?;
        if jobs.is_empty() {
            out.push(format!(
                "{workflow} declares no job the timeout gate can read"
            ));
        }
        for (job, keys) in jobs {
            let got = keys.get("timeout-minutes");
            if keys.contains_key("uses") {
                if got.is_some() {
                    out.push(format!("{workflow} job '{job}' calls a reusable workflow and cannot take timeout-minutes"));
                }
                continue;
            }
            stale.remove(&job);
            if got.is_none() {
                out.push(format!("{workflow} job '{job}' has no timeout-minutes -- a hung job burns GitHub's 360-minute default"));
            }
            match (got, table.get(&job).map(show)) {
                (_, None) => out.push(format!(
                    "{workflow} job '{job}' is not in [ci.job_timeout_minutes]"
                )),
                (Some(got), Some(want)) if *got != want => out.push(format!(
                    "{workflow} job '{job}' timeout-minutes {got} differs from [ci.job_timeout_minutes].{job} = {want}"
                )),
                _ => {}
            }
        }
    }
    for job in stale {
        out.push(format!(
            "[ci.job_timeout_minutes].{job} names no workflow job"
        ));
    }
    Ok(out)
}

// ---- Provisioning ----

/// Argument tokens: non-empty strings with no whitespace that cannot be read as an option.
fn tokens(value: Option<&Value>, name: &str) -> Res<Vec<String>> {
    let sound = |t: &String| {
        !t.is_empty() && !t.starts_with('-') && !t.contains(|c: char| c.is_whitespace())
    };
    value
        .and_then(|v| words(v, name).ok())
        .filter(|list| list.iter().all(sound))
        .ok_or_else(|| format!("{name} must be a list of non-empty argument tokens"))
}

/// [ci.fedora.repo_excludepkgs] as dnf --setopt=<repo id>.excludepkgs= options, so a repository
/// added for one package cannot also win the packages Fedora ships.
fn dnf_exclude_options(fedora: &Table) -> Res<Vec<String>> {
    let Some(table) = fedora.get("repo_excludepkgs") else {
        return Ok(Vec::new());
    };
    let table = table
        .as_table()
        .ok_or("[ci.fedora.repo_excludepkgs] must be a table")?;
    let repo_id = rx(r"^[A-Za-z0-9][A-Za-z0-9._:-]*$")?;
    let mut out = Vec::new();
    for (repo, patterns) in sorted(table) {
        if !repo_id.is_match(repo) {
            return Err(format!(
                "[ci.fedora.repo_excludepkgs] has invalid repo id {}",
                repr_str(repo)
            ));
        }
        let name = format!("[ci.fedora.repo_excludepkgs].{repo}");
        let patterns = tokens(Some(patterns), &name)?;
        if patterns.is_empty() || patterns.iter().any(|p| p.contains([',', '='])) {
            return Err(format!("{name} must list comma-free package patterns"));
        }
        let patterns = unique(patterns).join(",");
        out.push(format!("--setopt={repo}.excludepkgs={patterns}"));
    }
    Ok(out)
}

/// Adds one [packages.<name>] section to `out`, the sections it requires first.
fn package_closure(
    packages: &Table,
    name: &str,
    trail: &[&str],
    visited: &mut BTreeSet<String>,
    out: &mut Vec<String>,
) -> Res<()> {
    let path = [trail, &[name]].concat();
    if trail.contains(&name) {
        return Err(format!(
            "cyclic package section dependency: {}",
            path.join(" -> ")
        ));
    }
    if visited.contains(name) {
        return Ok(());
    }
    let section = packages.get(name).and_then(Value::as_table);
    let section = section.ok_or_else(|| format!("[ci.fedora] names missing [packages.{name}]"))?;
    if section
        .get("enable")
        .is_some_and(|e| e.as_bool() != Some(true))
    {
        return Err(format!("[ci.fedora] requires disabled [packages.{name}]"));
    }
    let own = tokens(section.get("pkgs"), &format!("[packages.{name}].pkgs"))?;
    if own.is_empty() {
        return Err(format!("[packages.{name}].pkgs is empty"));
    }
    if let Some(required) = section.get("requires_sections") {
        let required = tokens(
            Some(required),
            &format!("[packages.{name}].requires_sections"),
        )?;
        for dep in required {
            package_closure(packages, &dep, &path, visited, out)?;
        }
    }
    out.extend(own);
    visited.insert(name.to_owned());
    Ok(())
}

/// What one provisioning option prints, resolved from the vendor package sections.
fn fedora_arguments(ssot: &Table, ci: &Table, option: &str) -> Res<Vec<String>> {
    let fedora = ci.get("fedora").and_then(Value::as_table);
    let fedora = fedora.ok_or("mios.toml has no [ci.fedora] table")?;
    match option {
        "--fedora-image" => {
            let image = fedora.get("image").map(|i| Value::Array(vec![i.clone()]));
            tokens(image.as_ref(), "[ci.fedora].image")
        }
        "--dnf-repos" => tokens(fedora.get("repos"), "[ci.fedora].repos").map(unique),
        "--dnf-options" => dnf_exclude_options(fedora),
        _ => {
            let packages = sub(ssot, "packages")?;
            let (mut out, mut visited) = (Vec::new(), BTreeSet::new());
            for name in tokens(fedora.get("package_sets"), "[ci.fedora].package_sets")? {
                package_closure(&packages, &name, &[], &mut visited, &mut out)?;
            }
            out.extend(tokens(fedora.get("packages"), "[ci.fedora].packages")?);
            if out.is_empty() {
                return Err("[ci.fedora] resolves no DNF packages".into());
            }
            Ok(unique(out))
        }
    }
}

fn fedora_violations(root: &Path, ssot: &Table, ci: &Table) -> Res<Vec<String>> {
    let mut out = Vec::new();
    for option in FEDORA_OPTIONS {
        if let Err(e) = fedora_arguments(ssot, ci, option) {
            out.push(format!("{option}: {e}"));
        }
    }
    let Some(fedora) = ci.get("fedora").and_then(Value::as_table) else {
        return Ok(out);
    };
    let workflow = root.join(GITHUB_CI);
    let body = if workflow.is_file() {
        text(&workflow)?
    } else {
        String::new()
    };
    let resolved = rx(r#"(?m)--dnf-options\)"\s*$"#)?;
    let applied = rx(r"(?m)^\s*dnf install\b[^\n]*\$options\b[^\n]*\$packages\b")?;
    if set(fedora, "repo_excludepkgs").is_some()
        && !(resolved.is_match(&body) && applied.is_match(&body))
    {
        out.push("[ci.fedora.repo_excludepkgs] is set but mios-ci.yml never applies ci-suites.py --dnf-options to the package transaction".into());
    }
    if let Some(want) = set(fedora, "image") {
        let next_job = rx(r"(?m)^  \S")?;
        let container = rx(r"(?m)^    container:\s*\n\s+image:\s*(\S+)")?;
        let job = rx(r"(?m)^  drift-gate:\r?\n")?.find(&body).map(|start| {
            let rest = &body[start.end()..];
            &rest[..next_job.find(rest).map_or(rest.len(), |next| next.start())]
        });
        let got = job.and_then(|job| container.captures(job)?.get(1));
        if got.map(|image| unquoted(image.as_str())) != want.as_str() || got.is_none() {
            out.push("drift-gate container differs from [ci.fedora].image".into());
        }
    }
    Ok(out)
}

// ---- The dev container ----

/// Every way a dev Containerfile stops being the caller's image plus wiring.
fn devcontainer_violations(body: &str) -> Res<Vec<String>> {
    let (mut logical, mut open) = (Vec::new(), String::new());
    for line in body.lines().map(str::trim) {
        // A comment line inside a continued instruction does not end it.
        if line.starts_with('#') || (open.is_empty() && line.is_empty()) {
            continue;
        }
        if let Some(part) = line.strip_suffix('\\') {
            open.push_str(part);
            open.push(' ');
            continue;
        }
        logical.push(std::mem::take(&mut open) + line);
    }
    if !open.is_empty() {
        logical.push(open);
    }
    let op = |line: &String| {
        let word = line.split_whitespace().next();
        word.unwrap_or_default().to_uppercase()
    };
    let mut out = Vec::new();
    if logical.iter().any(|line| line.trim().is_empty()) {
        out.push("devcontainer Containerfile has a continuation with no instruction".into());
    }
    let froms: Vec<_> = (0..logical.len())
        .filter(|i| op(&logical[*i]) == "FROM")
        .collect();
    if let [only] = froms[..] {
        let from = &logical[only];
        if !from.split_whitespace().skip(1).eq(["${MIOS_IMAGE_REF}"]) {
            out.push(format!(
                "devcontainer {} is not FROM ${{MIOS_IMAGE_REF}}",
                repr_str(from)
            ));
        }
    } else {
        out.push(format!("devcontainer Containerfile has {} FROM lines; it must be one stage, FROM ${{MIOS_IMAGE_REF}}", froms.len()));
    }
    let arg = rx(r"(?i)^ARG\s+MIOS_IMAGE_REF(?:=|\s|$)")?;
    let before = &logical[..froms.first().copied().unwrap_or(logical.len())];
    let args: Vec<_> = before.iter().filter(|line| arg.is_match(line)).collect();
    if args.is_empty() {
        out.push("devcontainer declares no ARG MIOS_IMAGE_REF before FROM".into());
    }
    for (_, value) in args.iter().filter_map(|line| line.split_once('=')) {
        out.push(format!(
            "devcontainer ARG MIOS_IMAGE_REF carries the default {}. The caller supplies the core image.",
            repr_str(unquoted(value.trim()))
        ));
    }
    let install = rx(DEV_INSTALL)?;
    for line in &logical {
        match op(line).as_str() {
            "COPY" | "ADD" => out.push(format!(
                "devcontainer brings files into the image ({}); it adds only wiring",
                repr_str(&line.chars().take(60).collect::<String>())
            )),
            "RUN" => {
                if let Some(hit) = install.find(line) {
                    out.push(format!(
                        "devcontainer RUN installs {}. Install it in the OS image pipeline.",
                        repr_str(hit.as_str())
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The repository of an OCI reference: no digest, no tag.
fn image_repository(image: &str) -> &str {
    let name = image.split('@').next().unwrap_or_default();
    match name.rsplit_once(':') {
        Some((head, tail)) if !tail.contains('/') => head,
        _ => name,
    }
}

/// [image].ref and the image under the dev container must pull a repository that is published.
fn image_release_violations(image: &Table, dev_image: &str) -> Vec<String> {
    let released = image.get("released").and_then(Value::as_array);
    let released: Option<Vec<_>> = released.and_then(|names| {
        let names = names
            .iter()
            .map(|name| name.as_str().filter(|n| !n.is_empty()));
        names.collect()
    });
    let Some(released) = released.filter(|names| !names.is_empty()) else {
        return vec!["[image].released must list the published, verified repositories -- an absent release record is a broken gate, not an open one".into()];
    };
    let target = image.get("name").and_then(Value::as_str);
    let dev = format!("{DEV_CONTAINERFILE} MIOS_IMAGE_REF");
    let shipped = image.get("ref").and_then(Value::as_str).unwrap_or_default();
    let mut consumers = vec![("[image].ref", shipped), (&dev, dev_image)];
    consumers.retain(|(_, image)| !released.contains(&image_repository(image)));
    let say = |(label, image): (&str, &str)| {
        let why = if Some(image_repository(image)) == target {
            format!(
                "it is the publication target [image].name {}, which is not yet released",
                repr_str(target.unwrap_or_default())
            )
        } else {
            "that repository is not in [image].released".into()
        };
        format!(
            "{label} {} does not pull a released image: {why}. Choose from [image].released {}.",
            repr_str(image),
            repr_list(&released)
        )
    };
    consumers.into_iter().map(say).collect()
}

/// The non-empty text at a dotted key.
fn word_at<'a>(table: &'a Table, dotted: &str) -> Option<&'a str> {
    let mut parts = dotted.split('.');
    let first = table.get(parts.next()?)?;
    let node = parts.try_fold(first, |node, part| node.get(part))?;
    node.as_str().filter(|text| !text.is_empty())
}

fn or_none(text: Option<&str>) -> String {
    text.map_or_else(|| "None".to_owned(), repr_str)
}

/// The repo's dev Containerfile and every devcontainer.json against the SSOT's core image.
fn devcontainer_check(root: &Path, ssot: &Table) -> Res<Vec<String>> {
    let (ref_key, local_key) = (
        word_at(ssot, "ide.base_ref_key"),
        word_at(ssot, "ide.base_local_key"),
    );
    let core = ref_key.and_then(|key| Some((key, word_at(ssot, key)?)));
    let local = local_key.filter(|key| word_at(ssot, key).is_some());
    let (Some((ref_key, core_ref)), Some(local_key)) = (core, local) else {
        return Ok(vec!["[ide].base_ref_key / base_local_key do not resolve -- the dev container has no core image to be".into()]);
    };
    let path = root.join(DEV_CONTAINERFILE);
    if !path.is_file() {
        return Ok(vec![format!("{DEV_CONTAINERFILE} is missing")]);
    }
    let mut out = devcontainer_violations(&text(&path)?)?;
    out.extend(image_release_violations(&sub(ssot, "image")?, core_ref));
    let base = word_at(ssot, "build.images.devcontainer.build_args.MIOS_IMAGE_REF");
    if base != Some(local_key) {
        out.push(format!("[build.images.devcontainer].build_args.MIOS_IMAGE_REF {} would not layer on the core image selected by [ide].base_local_key = {}", or_none(base), repr_str(local_key)));
    }
    let image_key = word_at(ssot, "dotfiles.devcontainer.image_key");
    if image_key != Some(ref_key) {
        out.push(format!("[dotfiles.devcontainer].image_key {} is not the core image reference ([ide].base_ref_key = {})", or_none(image_key), repr_str(ref_key)));
    }
    let dotfiles = sub(ssot, "dotfiles")?;
    let surfaces = |table: &str, key: &str| -> Res<Vec<String>> {
        let table = sub(&dotfiles, table)?;
        let list = table.get(key).and_then(Value::as_array);
        Ok(list.into_iter().flatten().map(show).collect())
    };
    let built = surfaces("vscode", "client_portable_surfaces")?;
    let built = built
        .into_iter()
        .filter(|path| path.rsplit('/').next() == Some("devcontainer.json"))
        .map(|path| (path, "/build/args/MIOS_IMAGE_REF"));
    let run = surfaces("devcontainer", "image_surfaces")?;
    for (path, pointer) in built.chain(run.into_iter().map(|path| (path, "/image"))) {
        // The reason is named as the Python names it.
        let body = std::fs::read(root.join(&path)).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => "FileNotFoundError",
            _ => "OSError",
        });
        let body = body.and_then(|body| {
            let body = String::from_utf8(body).map_err(|_| "UnicodeDecodeError")?;
            serde_json::from_str::<serde_json::Value>(&body).map_err(|_| "JSONDecodeError")
        });
        let body = match body {
            Ok(body) => body,
            Err(why) => {
                out.push(format!("{path} cannot be read as JSON ({why})"));
                continue;
            }
        };
        let have = body.pointer(pointer).and_then(serde_json::Value::as_str);
        if have != Some(core_ref) {
            out.push(format!(
                "{path} {} {} is not the core image {} ({ref_key})",
                pointer[1..].replace('/', "."),
                or_none(have),
                repr_str(core_ref)
            ));
        }
    }
    Ok(out)
}

// ---- CPU admission ----

/// CPUs as an exact quota over period.
type Cpus = (i64, i64);

fn below(a: Cpus, b: Cpus) -> bool {
    i128::from(a.0) * i128::from(b.1) < i128::from(b.0) * i128::from(a.1)
}

/// `format(float, "g")` for a CPU count.
fn general((quota, period): Cpus) -> String {
    let value = quota as f64 / period as f64;
    let decimals = (5.0 - value.log10().floor()).max(0.0) as usize;
    let text = format!("{value:.decimals$}");
    if text.contains('.') {
        return text.trim_end_matches('0').trim_end_matches('.').to_owned();
    }
    text
}

fn cpu_minimum(root: &Path) -> Res<i64> {
    let ssot = ssot(root)?;
    let minimum = at(&ssot, "bootstrap.dev_vm.minimum_cpus").and_then(Value::as_integer);
    minimum
        .filter(|n| *n >= 4)
        .ok_or_else(|| "bootstrap.dev_vm.minimum_cpus must be an integer of at least four".into())
}

/// The CPU limit one cgroup directory sets; None when it has no CPU controller file or no limit.
fn quota(dir: &Path, unified: bool) -> Res<Option<Cpus>> {
    let failed = |e: String| format!("cannot establish CPU quota at {}: {e}", dir.display());
    let read = |name: &str| match std::fs::read_to_string(dir.join(name)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(e.to_string())),
    };
    let int = |text: &str| {
        text.trim().parse::<i64>().map_err(|_| {
            failed(format!(
                "invalid literal for int() with base 10: {}",
                repr_str(text)
            ))
        })
    };
    let (quota, period);
    if unified {
        let Some(limit) = read("cpu.max")? else {
            return Ok(None);
        };
        let [max, per] = limit.split_whitespace().collect::<Vec<_>>()[..] else {
            return Err(failed("cpu.max must contain quota and period".into()));
        };
        period = int(per)?;
        if period <= 0 {
            return Err(failed("CPU period must be positive".into()));
        }
        if max == "max" {
            return Ok(None);
        }
        quota = int(max)?;
    } else {
        let Some(limit) = read("cpu.cfs_quota_us")? else {
            return Ok(None);
        };
        quota = int(&limit)?;
        period = int(&read("cpu.cfs_period_us")?
            .ok_or_else(|| failed("CPU quota exists but its period is missing".into()))?)?;
        if quota == -1 && period > 0 {
            return Ok(None);
        }
    }
    if quota <= 0 || period <= 0 {
        return Err(failed("CPU quota and period must be positive".into()));
    }
    Ok(Some((quota, period)))
}

/// The smallest quota of this process's cgroups and their visible ancestors.
fn cgroup_quota(cgroup: &str, mountinfo: &str) -> Res<Option<Cpus>> {
    let mut memberships = BTreeMap::new();
    for line in cgroup.lines() {
        let mut fields = line.splitn(3, ':').skip(1);
        let (Some(controllers), Some(membership)) = (fields.next(), fields.next()) else {
            return Err(format!(
                "cannot establish CPU cgroup membership: malformed line {}",
                repr_str(line)
            ));
        };
        memberships.extend(controllers.split(',').map(|c| (c, membership)));
    }
    let octal = rx(r"\\([0-7]{3})")?;
    let decode = |field: &str| {
        let char_of = |m: &regex::Captures| {
            let code = u32::from_str_radix(&m[1], 8).ok();
            code.and_then(char::from_u32).map(String::from)
        };
        PathBuf::from(&*octal.replace_all(field, |m: &regex::Captures| {
            char_of(m).unwrap_or_else(|| m[0].to_owned())
        }))
    };
    let mut smallest: Option<Cpus> = None;
    let mut matched = false;
    for line in mountinfo.lines() {
        let Some((mount, filesystem)) = line.split_once(" - ") else {
            continue;
        };
        let mount: Vec<_> = mount.split_whitespace().collect();
        let filesystem: Vec<_> = filesystem.split_whitespace().collect();
        if mount.len() < 6 || filesystem.len() < 3 {
            continue;
        }
        let unified = filesystem[0] == "cgroup2";
        let cpu = filesystem[0] == "cgroup" && filesystem[2].split(',').any(|o| o == "cpu");
        if !unified && !cpu {
            continue;
        }
        let Some(member) = memberships.get(if unified { "" } else { "cpu" }) else {
            continue;
        };
        if !member.starts_with('/') || member.split('/').any(|part| part == "..") {
            return Err("CPU cgroup membership is not a rooted kernel path".into());
        }
        let Ok(relative) = Path::new(member).strip_prefix(decode(mount[3])) else {
            continue;
        };
        let mountpoint = decode(mount[4]);
        let current: PathBuf = mountpoint.join(relative).components().collect();
        if !current.is_dir() {
            return Err(format!(
                "CPU cgroup directory is unavailable: {}",
                current.display()
            ));
        }
        matched = true;
        for dir in current.ancestors() {
            if let Some(limit) = quota(dir, unified)? {
                if smallest.is_none_or(|s| below(limit, s)) {
                    smallest = Some(limit);
                }
            }
            if dir == mountpoint {
                break;
            }
        }
    }
    if !matched && (memberships.contains_key("") || memberships.contains_key("cpu")) {
        return Err(
            "CPU cgroup limits are not visible; cannot verify the minimum allocation".into(),
        );
    }
    Ok(smallest)
}

/// Kernel affinity and cgroup quotas together, fractions kept.
fn effective_cpus() -> Res<Cpus> {
    let read = |path: &str| {
        std::fs::read_to_string(path)
            .map_err(|e| format!("cannot establish CPU cgroup membership: {path}: {e}"))
    };
    let quota = cgroup_quota(&read("/proc/self/cgroup")?, &read("/proc/self/mountinfo")?)?;
    let usable = std::thread::available_parallelism()
        .map_err(|e| format!("cannot establish host CPU capacity: {e}"))?;
    let usable = i64::try_from(usable.get()).map_err(|e| e.to_string())?;
    Ok(capacity(quota, usable))
}

fn capacity(quota: Option<Cpus>, usable: i64) -> Cpus {
    // `usable` is the affinity, or a smaller quota rounded down: then the quota itself is exact.
    quota
        .filter(|(quota, period)| quota / period <= usable)
        .unwrap_or((usable, 1))
}

fn admit(
    root: &Path,
    requested: Option<&str>,
    available: impl FnOnce() -> Res<Cpus>,
) -> Res<String> {
    let minimum = cpu_minimum(root)?;
    if let Some(requested) = requested {
        if !rx(r"^[0-9]+(?:\.[0-9]+)?$")?.is_match(requested) {
            return Err("CPU allocation must be a finite positive number".into());
        }
        // The minimum is whole, so the fraction cannot decide; an unparsable whole part is huge.
        let whole = requested.split('.').next().unwrap_or_default();
        if whole.parse::<i64>().is_ok_and(|n| n < minimum) {
            return Err(format!(
                "CPU allocation {requested} is below required minimum {minimum}"
            ));
        }
    }
    let available = available()?;
    if below(available, (minimum, 1)) {
        return Err(format!(
            "effective host CPU capacity {} is below required minimum {minimum}",
            general(available)
        ));
    }
    Ok(format!(
        "[ci-cpu] minimum={minimum} requested={} effective_host={}",
        requested.unwrap_or("host-only"),
        general(available)
    ))
}

/// Rejects an invalid allocation before a caller creates a container or VM.
fn require_cpus(root: &Path, requested: Option<&str>) -> Reply {
    admit(root, requested, effective_cpus).map_or_else(
        |e| Reply::fail(1, format!("CPU admission rejected: {e}")),
        Reply::ok,
    )
}

// ---- The program ----

/// The image tags CI publishes, from [image.streams].
fn tag_plan(ssot: &Table, date: Option<&String>) -> Res<Reply> {
    const STREAMS: [&str; 3] = ["testing", "stable", "dated"];
    let streams = sub(&sub(ssot, "image")?, "streams")?;
    let tag = |stream: &str| set(streams.get(stream)?.as_table()?, "tag");
    let missing: Vec<_> = STREAMS.into_iter().filter(|s| tag(s).is_none()).collect();
    if !missing.is_empty() {
        let why = format!(
            "[image.streams] lacks {}: the tag plan needs testing, stable and dated streams",
            missing.join(", ")
        );
        return Ok(Reply::fail(1, why));
    }
    let day = match date.filter(|d| !d.is_empty()) {
        Some(date) => date.clone(),
        None => {
            let format = set(&streams, "dated_format").map_or_else(|| "%Y%m%d".into(), show);
            let mut clock = Command::new("date");
            let out = clock
                .args(["-u", &format!("+{format}")])
                .output()
                .map_err(|e| format!("date: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
        }
    };
    let tags = STREAMS.into_iter().filter_map(tag).map(|tag| {
        let tag = tag.as_str().ok_or("[image.streams] tag must be a string")?;
        Ok(tag.replace("{date}", &day))
    });
    Ok(Reply::ok(tags.collect::<Res<Vec<_>>>()?.join("\n")))
}

fn run(root: &Path, args: &[String]) -> Res<Reply> {
    let given = |flag: &str| args.iter().any(|a| a == flag);
    match args {
        [only] if only == "--require-host-cpus" => return Ok(require_cpus(root, None)),
        _ if given("--require-host-cpus") => {
            return Ok(Reply::fail(2, "usage: ci-suites.py --require-host-cpus"));
        }
        [flag, requested] if flag == "--require-cpus" => {
            return Ok(require_cpus(root, Some(requested)));
        }
        _ if given("--require-cpus") => {
            let usage = "usage: ci-suites.py --require-cpus <allocation>";
            return Ok(Reply::fail(2, usage));
        }
        _ => {}
    }
    let (ssot, ci) = load(root)?;
    if ci.is_empty() {
        return Ok(Reply {
            code: 1,
            ..Reply::ok(NO_REGISTRY)
        });
    }
    if given("--matrix") {
        return matrix(&ci);
    }
    if given("--tag-plan") {
        return tag_plan(&ssot, args.iter().find(|a| *a != "--tag-plan"));
    }
    if given("--check") {
        let (found, summary) = coverage(root, &ssot, &ci)?;
        return Ok(Reply {
            code: i32::from(!found.is_empty()),
            out: Some(found.join("\n")),
            err: found.is_empty().then(|| format!("[ci-suites] {summary}")),
        });
    }
    if given("--python-packages") {
        let python = sub(&ci, "python")?;
        let files = list(&python, "requirements")?;
        let mut out: Vec<_> = files.iter().map(|f| format!("-r {f}")).collect();
        out.extend(list(&python, "packages")?);
        return Ok(Reply::ok(out.join(" ")));
    }
    if let Some(option) = FEDORA_OPTIONS.into_iter().find(|o| given(o)) {
        let out = fedora_arguments(&ssot, &ci, option).map_err(|e| format!("{option}: {e}"))?;
        return Ok(Reply::ok(out.join(" ")));
    }
    if given("--suite-timeout") {
        let seconds = positive(ci.get("suite_timeout_s"))
            .ok_or("[ci].suite_timeout_s is absent or not a positive integer")?;
        return Ok(Reply::ok(seconds.to_string()));
    }
    if given("--tool-skips") {
        let skips = sub(&ci, "tool_skips")?;
        let skips: Vec<_> = sorted(&skips).into_keys().map(String::as_str).collect();
        return Ok(Reply::ok(skips.join("\n")));
    }
    for (i, arg) in args.iter().enumerate() {
        let tier = match args.get(i + 1) {
            Some(next) if arg == "--tier" => Some(next.as_str()),
            _ => arg.strip_prefix("--tier="),
        };
        if let Some(tier) = tier {
            return list_tier(root, &ci, tier);
        }
    }
    Ok(Reply::fail(2, USAGE))
}

fn reply(root: &Path, args: &[String]) -> Reply {
    run(root, args).unwrap_or_else(|e| Reply::fail(1, e))
}

fn tool(args: &[String]) -> i32 {
    let named = ["MIOS_DRIFT_ROOT", "MIOS_ROOT"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|root| !root.is_empty())
        .map(PathBuf::from);
    let root = named.or_else(|| std::env::current_dir().ok());
    let reply = reply(&root.unwrap_or_else(|| PathBuf::from(".")), args);
    if let Some(out) = reply.out {
        println!("{out}");
    }
    if let Some(err) = reply.err {
        eprintln!("{err}");
    }
    reply.code
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::registrations::fixture::*;
    use crate::port::support::SSOT;

    const CI: &str = r#"
[image]
name = "example/next"
ref = "example/os:1"
core_ref = "example/os:core"
core_local = "localhost/core"
released = ["example/os"]
[ide]
base_ref_key = "image.core_ref"
base_local_key = "image.core_local"
[dotfiles.vscode]
client_portable_surfaces = [".vscode/settings.json", ".devcontainer/devcontainer.json"]
[dotfiles.devcontainer]
image_key = "image.core_ref"
image_surfaces = [".devcontainer/run/devcontainer.json"]
[image.streams]
dated_format = "day"
testing = { tag = "testing" }
stable = { tag = "stable" }
dated = { tag = "{date}" }
[build.images.devcontainer.build_args]
MIOS_IMAGE_REF = "image.core_local"
[packages.base]
pkgs = ["make", "git"]
[packages.dev]
pkgs = ["gcc", "make"]
requires_sections = ["base"]
[ci]
max_exempt_suites = 0
max_unclaimed_suites = 0
suite_timeout_s = 60
runners = ["tests/run-suites.sh"]
[ci.tier_matrix]
order = ["unit"]
timeout_minutes = { unit = 5 }
[ci.tiers]
unit = ["tests/test-a.sh"]
[ci.globs.tools]
dir = "tools"
glob = "test_*.py"
[ci.smoke]
build_timeout_minutes = 8
[ci.job_timeout_minutes]
drift-gate = 9
[ci.python]
requirements = ["requirements.txt"]
packages = ["pyflakes"]
[ci.fedora]
image = "example/ci:1"
repos = []
package_sets = ["dev"]
packages = ["jq"]
[ci.fedora.repo_excludepkgs]
vendor-prod = ["sdk*", "rt*", "sdk*"]
alpha = ["x"]
"#;
    const WORKFLOW: &str = "jobs:
  caller:
    uses: ./.github/workflows/other.yml
  drift-gate:
    container:
      image: example/ci:1
    timeout-minutes: 9
    steps:
      - name: suites
        timeout-minutes: 5
        run: |
          options=\"$(python3 ./tools/ci-suites.py --dnf-options)\"
          dnf install -y $options $packages
          # bash tests/run-suites.sh lint
          bash tests/run-suites.sh unit
";
    const CONTAINERFILE: &str = "# comment: dnf install in a comment is fine
ARG MIOS_IMAGE_REF
FROM ${MIOS_IMAGE_REF}
RUN set -e; \\
    systemd-tmpfiles --create; \\
    # dnf install here too
    install -d -m 0755 /workspaces
ENV MIOS_DEVCONTAINER=1
";

    fn base() -> tempfile::TempDir {
        tree(&[
            (SSOT, CI),
            (GITHUB_CI, WORKFLOW),
            (FORGEJO_CI, WORKFLOW),
            (DEV_CONTAINERFILE, CONTAINERFILE),
            (
                ".devcontainer/devcontainer.json",
                r#"{"build": {"args": {"MIOS_IMAGE_REF": "example/os:core"}}}"#,
            ),
            (
                ".devcontainer/run/devcontainer.json",
                r#"{"image": "example/os:core"}"#,
            ),
            ("tests/run-suites.sh", "python3 tools/ci-suites.py\n"),
            ("tests/test-a.sh", ""),
            ("tools/test_b.py", ""),
        ])
    }

    /// Name, planted changes, what the check says.
    type Row = (
        &'static str,
        &'static [Edit<'static>],
        &'static [&'static str],
    );

    const CLEAN: &str = "ok: 2 suite(s) registered across 1 tier(s); 0/0 exempt";
    const B_UNCLAIMED: &str = "tools/test_b.py is a tracked test file that no tier or glob claims and is not in [ci.exempt] or [ci.unclaimed]";
    const LINT_GITHUB: &str = ".github/workflows/mios-ci.yml never runs the 'lint' tier";
    const LINT_FORGEJO: &str = ".forgejo/workflows/build-mios.yml never runs the 'lint' tier";
    const UNAPPLIED: &str = "[ci.fedora.repo_excludepkgs] is set but mios-ci.yml never applies ci-suites.py --dnf-options to the package transaction";
    const NO_FEDORA: [&str; 4] = [
        "--dnf-repos: mios.toml has no [ci.fedora] table",
        "--dnf-options: mios.toml has no [ci.fedora] table",
        "--dnf-packages: mios.toml has no [ci.fedora] table",
        "--fedora-image: mios.toml has no [ci.fedora] table",
    ];

    const SUITES: &[Row] = &[
        ("a registered tree", &[], &[CLEAN]),
        (
            "a listed suite that is gone, and the one it replaced",
            &[Swap(SSOT, "\"tests/test-a.sh\"", "\"tests/gone.sh\"")],
            &[
                "[ci.tiers].unit lists tests/gone.sh, which does not exist",
                "tests/test-a.sh is tracked but runs in no tier and is not exempt",
            ],
        ),
        (
            "a test file outside the scanned directories",
            &[Put("usr/lib/test_hidden.py", ""), Put("web/home.test.ts", ""), Put("tests/fixtures/test_data.py", "")],
            &[
                "usr/lib/test_hidden.py is a tracked test file that no tier or glob claims and is not in [ci.exempt] or [ci.unclaimed]",
                "web/home.test.ts is a tracked test file that no tier or glob claims and is not in [ci.exempt] or [ci.unclaimed]",
            ],
        ),
        (
            "a suite in two tiers, one of which no publisher runs",
            &[
                Swap(SSOT, "[ci.tiers]", "[ci.tiers]\nlint = [\"tests/test-a.sh\"]"),
                Swap(SSOT, "order = [\"unit\"]\ntimeout_minutes = { unit = 5 }", "order = [\"lint\", \"unit\"]\ntimeout_minutes = { lint = 1, unit = 5 }"),
            ],
            &[
                "tests/test-a.sh is registered in both lint and unit",
                "tests/test-a.sh is claimed by 2 tiers/globs ([ci.tiers].lint, [ci.tiers].unit) -- it must be claimed exactly once",
                LINT_GITHUB,
                LINT_FORGEJO,
            ],
        ),
        (
            "a suite a tier and a glob both claim",
            &[Swap(SSOT, "[ci.smoke]", "[ci.globs.t]\ndir = \"tests\"\nglob = \"test-*.sh\"\ntier = \"unit\"\n[ci.smoke]")],
            &["tests/test-a.sh is claimed by 2 tiers/globs ([ci.tiers].unit, [ci.globs.t]) -- it must be claimed exactly once"],
        ),
        ("no tier order", &[Swap(SSOT, "order = [\"unit\"]\n", "")], &["[ci.tier_matrix].order is absent: no tier matrix"]),
        (
            "a tier missing from the order",
            &[Swap(SSOT, "order = [\"unit\"]", "order = [\"lint\"]")],
            &[
                "[ci.tier_matrix].order ['lint'] must name each [ci.tiers] tier ['unit'] once",
                "[ci.tier_matrix].timeout_minutes.lint is not a positive integer: ci suite timeout",
            ],
        ),
        (
            "a tier the order names twice",
            &[Swap(SSOT, "order = [\"unit\"]", "order = [\"unit\", \"unit\"]")],
            &["[ci.tier_matrix].order ['unit', 'unit'] must name each [ci.tiers] tier ['unit'] once"],
        ),
        ("a tier without a timeout", &[Swap(SSOT, "{ unit = 5 }", "{ unit = 0 }")], &["[ci.tier_matrix].timeout_minutes.unit is not a positive integer: ci suite timeout"]),
        (
            "a number in the order names no tier",
            &[
                Swap(SSOT, "[ci.tiers]", "[ci.tiers]\n1 = []"),
                Swap(SSOT, "order = [\"unit\"]\ntimeout_minutes = { unit = 5 }", "order = [1, \"unit\"]\ntimeout_minutes = { 1 = 5, unit = 5 }"),
            ],
            &[
                "[ci.tier_matrix].order [1, 'unit'] must name each [ci.tiers] tier ['1', 'unit'] once",
                "[ci.tier_matrix].timeout_minutes.1 is not a positive integer: ci suite timeout",
                ".github/workflows/mios-ci.yml never runs the '1' tier",
                ".forgejo/workflows/build-mios.yml never runs the '1' tier",
            ],
        ),
        (
            "a glob whose directory is gone",
            &[Swap(SSOT, "dir = \"tools\"", "dir = \"tool\"")],
            &[
                "[ci.globs.tools] dir 'tool' is not a directory -- a renamed dir registers zero suites and says nothing",
                B_UNCLAIMED,
            ],
        ),
        (
            "a glob that matches nothing",
            &[Swap(SSOT, "test_*.py", "check_*.py")],
            &[
                "[ci.globs.tools] 'tools/check_*.py' matches no file -- an empty glob removes every suite it used to supply without moving a count anything watches",
                B_UNCLAIMED,
            ],
        ),
        (
            "a glob member skipped with a reason and unclaimed with one",
            &[
                Put("tools/test_c.py", ""),
                Swap(SSOT, "glob = \"test_*.py\"", "glob = \"test_*.py\"\nskip = [\"test_c.py\"]\nskip_reason = \"needs a database\"\n[ci.unclaimed]\n\"tools/test_c.py\" = \"needs a database\""),
                Swap(SSOT, "max_unclaimed_suites = 0", "max_unclaimed_suites = 1"),
            ],
            &[CLEAN],
        ),
        (
            "a stale skip without a reason",
            &[Swap(SSOT, "glob = \"test_*.py\"", "glob = \"test_*.py\"\nskip = [\"test_gone.py\"]\nskip_reason = \" \"")],
            &[
                "[ci.globs.tools] skips 1 suite(s) with no skip_reason -- a skip is an exemption",
                "[ci.globs.tools] skip 'test_gone.py' names no tools/test_*.py file -- a stale skip would silently exempt the next suite given that name",
            ],
        ),
        (
            "a runner that is gone and one that never reads the registry",
            &[
                Swap(SSOT, "runners = [", "runners = [\"tests/gone.sh\", "),
                Put("tests/run-suites.sh", "true\n"),
            ],
            &[
                "[ci].runners lists tests/gone.sh, which does not exist",
                "[ci].runners tests/run-suites.sh never reads the suite registry, so it is not a harness -- a suite listed here runs nowhere and never touches [ci].max_exempt_suites",
            ],
        ),
        (
            "a fixture helper of a registered suite",
            &[
                Put("tests/fixtures/rdp/meter.sh", "seconds=$1\n"),
                Swap(SSOT, "[ci.smoke]", "[ci.fixture_helpers]\n\"tests/fixtures/rdp/meter.sh\" = \"tests/test-a.sh\"\n[ci.smoke]"),
            ],
            &[CLEAN],
        ),
        (
            "fixture helpers that are none",
            &[
                Put("tests/fixtures/meter.sh", ""),
                Put("tests/fixtures/test-x.sh", ""),
                Swap(SSOT, "[ci.smoke]", "[ci.fixture_helpers]\n\"tests/fixtures/meter.sh\" = \"tests/not-registered.py\"\n\"tests/test-a.sh\" = \"tests/test-a.sh\"\n\"tests/fixtures/gone.sh\" = \"tests/test-a.sh\"\n\"tests/fixtures/test-x.sh\" = \"tests/test-a.sh\"\n\"tests/fixtures/../run-suites.sh\" = \"tests/test-a.sh\"\n[ci.smoke]"),
            ],
            &[
                "[ci.fixture_helpers] tests/fixtures/../run-suites.sh is not a fixture helper",
                "[ci.fixture_helpers] tests/fixtures/gone.sh does not exist",
                "[ci.fixture_helpers] tests/fixtures/meter.sh owner tests/not-registered.py runs in no tier",
                "[ci.fixture_helpers] tests/fixtures/test-x.sh is not a fixture helper",
                "[ci.fixture_helpers] tests/test-a.sh is not a fixture helper",
                "[ci.fixture_helpers] tests/test-a.sh has conflicting classifications",
            ],
        ),
        (
            "an exemption that names its task",
            &[
                Put("tests/b.sh", ""),
                Swap(SSOT, "max_exempt_suites = 0", "max_exempt_suites = 1"),
                Swap(SSOT, "[ci.smoke]", "[ci.exempt]\n\"tests/b.sh\" = \"task_7 returns it\"\n[ci.smoke]"),
            ],
            &["ok: 2 suite(s) registered across 1 tier(s); 1/1 exempt"],
        ),
        (
            "exemptions over the ceiling, without a reason or a task, and of a registered suite",
            &[Swap(SSOT, "[ci.smoke]", "[ci.exempt]\na = \"\"\nb = \"   \"\nc = \"needs an image\"\nd = \"see subtask_12x for why\"\n\"tests/test-a.sh\" = \"task_7\"\n[ci.smoke]")],
            &[
                "[ci.exempt] a carries no reason",
                "[ci.exempt] b carries no reason",
                "[ci.exempt] c names no owning task_NNNN -- an exemption is temporary, so its reason must name the task that returns it to a tier or retires it",
                "[ci.exempt] d names no owning task_NNNN -- an exemption is temporary, so its reason must name the task that returns it to a tier or retires it",
                "tests/test-a.sh is both exempt and registered in unit",
                "exempt suites 5 > ceiling 0",
            ],
        ),
        (
            "no ceilings",
            &[Swap(SSOT, "max_exempt_suites = 0\nmax_unclaimed_suites = 0\n", "")],
            &[
                "[ci] has no max_unclaimed_suites -- an absent ceiling is a broken ratchet",
                "[ci] has no max_exempt_suites -- an absent ceiling is a broken ratchet, not an open one",
            ],
        ),
        (
            "unclaimed entries that are claimed, stale, without a reason and over the ceiling",
            &[Swap(SSOT, "[ci.smoke]", "[ci.unclaimed]\n\"gone/test_c.py\" = \" \"\n\"tools/test_b.py\" = \"r\"\n[ci.smoke]")],
            &[
                "[ci.unclaimed] tools/test_b.py is now claimed; remove the entry",
                "[ci.unclaimed] gone/test_c.py is not a tracked test file outside the scan; stale entry",
                "[ci.unclaimed] gone/test_c.py carries no reason",
                "unclaimed test files 2 > ceiling 0",
            ],
        ),
        (
            "a registered suite that may skip",
            &[
                Swap(SSOT, "suite_timeout_s", "max_tool_skips = 1\nsuite_timeout_s"),
                Swap(SSOT, "[ci.smoke]", "[ci.tool_skips]\n\"tests/test-a.sh\" = \"mktool: no package\"\n[ci.smoke]"),
            ],
            &[CLEAN],
        ),
        (
            "tool skips of no suite, for no tool and over no ceiling",
            &[Swap(SSOT, "[ci.smoke]", "[ci.tool_skips]\n\"tests/none.sh\" = \"mktool\"\n\"tests/test-a.sh\" = \"  \"\n[ci.smoke]")],
            &[
                "[ci.tool_skips] tests/none.sh runs in no tier -- only a registered suite may skip",
                "[ci.tool_skips] tests/test-a.sh names no missing tool",
                "tool-skipping suites 2 > ceiling 0",
            ],
        ),
        (
            "a publisher that is gone",
            &[Del(FORGEJO_CI)],
            &[".forgejo/workflows/build-mios.yml is missing -- both publishers must run the tiers"],
        ),
        (
            "a publisher whose step is switched off",
            &[Swap(FORGEJO_CI, "- name: suites", "- if: false")],
            &[
                ".forgejo/workflows/build-mios.yml has no live 'run:' step at all -- parity is read off executed commands, not off the file's text",
                ".forgejo/workflows/build-mios.yml never runs the 'unit' tier",
            ],
        ),
        (
            "a publisher whose tier is commented out",
            &[Swap(FORGEJO_CI, "bash tests/run-suites.sh unit", "true # bash tests/run-suites.sh unit")],
            &[".forgejo/workflows/build-mios.yml never runs the 'unit' tier"],
        ),
        ("a tree git cannot list", &[Del(".git")], &["cannot enumerate tracked suites: git ls-files failed in ROOT (exit 128): *", "cannot enumerate test files: git ls-files failed in ROOT (exit 128): *"]),
        ("no registry", &[Put(SSOT, "")], &[NO_REGISTRY]),
        ("a registry that is no table", &[Put(SSOT, "ci = 1")], &["cannot run: ci must be a table"]),
        ("an SSOT that does not parse", &[Put(SSOT, "ci = [")], &["cannot run: mios.toml unreadable: ROOT/usr/share/mios/mios.toml: *"]),
        // Provisioning.
        ("a disabled package section", &[Swap(SSOT, "requires_sections", "enable = false\nrequires_sections")], &["--dnf-packages: [ci.fedora] requires disabled [packages.dev]"]),
        ("a missing package section", &[Swap(SSOT, "[packages.dev]", "[packages.other]")], &["--dnf-packages: [ci.fedora] names missing [packages.dev]"]),
        ("a missing required section", &[Swap(SSOT, "= [\"base\"]", "= [\"gone\"]")], &["--dnf-packages: [ci.fedora] names missing [packages.gone]"]),
        ("package sections in a circle", &[Swap(SSOT, "\"git\"]", "\"git\"]\nrequires_sections = [\"dev\"]")], &["--dnf-packages: cyclic package section dependency: dev -> base -> dev"]),
        ("an empty package section", &[Swap(SSOT, "[\"make\", \"git\"]", "[]")], &["--dnf-packages: [packages.base].pkgs is empty"]),
        (
            "no package at all",
            &[Swap(SSOT, "package_sets = [\"dev\"]\npackages = [\"jq\"]", "package_sets = []\npackages = []")],
            &["--dnf-packages: [ci.fedora] resolves no DNF packages"],
        ),
        (
            "a provisioning table without its keys",
            &[Swap(SSOT, "image = \"example/ci:1\"\nrepos = []\npackage_sets = [\"dev\"]", "")],
            &[
                "--dnf-repos: [ci.fedora].repos must be a list of non-empty argument tokens",
                "--dnf-packages: [ci.fedora].package_sets must be a list of non-empty argument tokens",
                "--fedora-image: [ci.fedora].image must be a list of non-empty argument tokens",
            ],
        ),
        ("no provisioning table", &[Swap(SSOT, "[ci.fedora", "[other")], &NO_FEDORA),
        ("a provisioning table of another type", &[Swap(SSOT, "[ci.fedora", "[other"), Swap(SSOT, "[ci]", "[ci]\nfedora = \"wrong type\"")], &NO_FEDORA),
        ("excludes the workflow never reads", &[Swap(GITHUB_CI, "--dnf-options", "--dnf-gone")], &[UNAPPLIED]),
        ("excludes the workflow never applies", &[Swap(GITHUB_CI, "$options $packages", "$packages")], &[UNAPPLIED]),
        (
            "nothing to exclude and nothing applied",
            &[
                Swap(SSOT, "vendor-prod = [\"sdk*\", \"rt*\", \"sdk*\"]\nalpha = [\"x\"]", ""),
                Swap(GITHUB_CI, "$options $packages", "$packages"),
            ],
            &[CLEAN],
        ),
        ("another CI image", &[Swap(SSOT, "example/ci:1", "example/ci:2")], &["drift-gate container differs from [ci.fedora].image"]),
        // The dev container.
        (
            "an image written into FROM",
            &[Swap(DEV_CONTAINERFILE, "FROM ${MIOS_IMAGE_REF}", "FROM example/os:1")],
            &["devcontainer 'FROM example/os:1' is not FROM ${MIOS_IMAGE_REF}"],
        ),
        (
            "FROM another spelling",
            &[Swap(DEV_CONTAINERFILE, "FROM ${MIOS_IMAGE_REF}", "FROM $MIOS_IMAGE_REF")],
            &["devcontainer 'FROM $MIOS_IMAGE_REF' is not FROM ${MIOS_IMAGE_REF}"],
        ),
        (
            "an image default",
            &[Swap(DEV_CONTAINERFILE, "ARG MIOS_IMAGE_REF\n", "ARG MIOS_IMAGE_REF='example/os:1'\n")],
            &["devcontainer ARG MIOS_IMAGE_REF carries the default 'example/os:1'. The caller supplies the core image."],
        ),
        (
            "no image argument",
            &[Swap(DEV_CONTAINERFILE, "ARG MIOS_IMAGE_REF\n", "")],
            &["devcontainer declares no ARG MIOS_IMAGE_REF before FROM"],
        ),
        (
            "a second stage",
            &[Swap(DEV_CONTAINERFILE, "ARG", "FROM example/builder AS b\nRUN true\nARG")],
            &[
                "devcontainer Containerfile has 2 FROM lines; it must be one stage, FROM ${MIOS_IMAGE_REF}",
                "devcontainer declares no ARG MIOS_IMAGE_REF before FROM",
            ],
        ),
        (
            "every kind of install",
            &[Swap(
                DEV_CONTAINERFILE,
                "ENV",
                "RUN set -e; \\\n  # why\n  dnf -y install jq
RUN dnf install -y git
RUN dnf5 -y install ripgrep
RUN rpm -Uvh x.rpm
RUN python3 -m pip install fastapi
RUN pip3 install x
RUN npm install -g x
RUN rustup-init -y
RUN cargo install just
RUN curl -fsSL https://x -o x
RUN git clone https://x
RUN flatpak install -y x
RUN bash automation/55-native-build.sh
RUN python3 /usr/libexec/mios/mios-mcp-server --agent-cli --install
ENV",
            )],
            &[
                "devcontainer RUN installs 'dnf -y install'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'dnf install'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'dnf5 -y install'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'rpm -U'. Install it in the OS image pipeline.",
                "devcontainer RUN installs '-m pip install'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'pip3 install'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'npm install'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'rustup-init'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'cargo install'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'curl'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'git clone'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'flatpak install'. Install it in the OS image pipeline.",
                "devcontainer RUN installs '55-native-build.sh'. Install it in the OS image pipeline.",
                "devcontainer RUN installs 'mios-mcp-server'. Install it in the OS image pipeline.",
            ],
        ),
        (
            "files brought into the image",
            &[Swap(DEV_CONTAINERFILE, "ENV", "COPY usr/ /usr/\nADD a /a\nENV")],
            &[
                "devcontainer brings files into the image ('COPY usr/ /usr/'); it adds only wiring",
                "devcontainer brings files into the image ('ADD a /a'); it adds only wiring",
            ],
        ),
        ("a continuation of nothing", &[Swap(DEV_CONTAINERFILE, "ENV", "\\\n\nENV")], &["devcontainer Containerfile has a continuation with no instruction"]),
        ("no dev Containerfile", &[Del(DEV_CONTAINERFILE)], &[".devcontainer/Containerfile is missing"]),
        ("no image to be", &[Swap(SSOT, "core_ref = \"example/os:core\"", "core_ref = \"\"")], &["[ide].base_ref_key / base_local_key do not resolve -- the dev container has no core image to be"]),
        ("no local image", &[Swap(SSOT, "core_local = \"localhost/core\"", "")], &["[ide].base_ref_key / base_local_key do not resolve -- the dev container has no core image to be"]),
        (
            "a dev build on a registry image",
            &[Swap(SSOT, "MIOS_IMAGE_REF = \"image.core_local\"", "MIOS_IMAGE_REF = \"image.ref\"")],
            &["[build.images.devcontainer].build_args.MIOS_IMAGE_REF 'image.ref' would not layer on the core image selected by [ide].base_local_key = 'image.core_local'"],
        ),
        (
            "editor settings of another image",
            &[Swap(SSOT, "image_key = \"image.core_ref\"", "image_key = \"image.ref\"")],
            &["[dotfiles.devcontainer].image_key 'image.ref' is not the core image reference ([ide].base_ref_key = 'image.core_ref')"],
        ),
        (
            "devcontainer.json files of other images",
            &[
                Swap(".devcontainer/devcontainer.json", "os:core", "os:1"),
                Swap(".devcontainer/run/devcontainer.json", "\"image\"", "\"name\""),
            ],
            &[
                ".devcontainer/devcontainer.json build.args.MIOS_IMAGE_REF 'example/os:1' is not the core image 'example/os:core' (image.core_ref)",
                ".devcontainer/run/devcontainer.json image None is not the core image 'example/os:core' (image.core_ref)",
            ],
        ),
        (
            "devcontainer.json files that are no JSON or gone",
            &[Swap(".devcontainer/devcontainer.json", "}", ""), Del(".devcontainer/run/devcontainer.json")],
            &[".devcontainer/devcontainer.json cannot be read as JSON (JSONDecodeError)", ".devcontainer/run/devcontainer.json cannot be read as JSON (FileNotFoundError)"],
        ),
        // Job timeouts.
        (
            "a job only its step bounds",
            &[Swap(GITHUB_CI, "    timeout-minutes: 9\n", "")],
            &[".github/workflows/mios-ci.yml job 'drift-gate' has no timeout-minutes -- a hung job burns GitHub's 360-minute default"],
        ),
        (
            "a job timeout other than the SSOT's",
            &[Swap(GITHUB_CI, "timeout-minutes: 9", "timeout-minutes: 20")],
            &[".github/workflows/mios-ci.yml job 'drift-gate' timeout-minutes 20 differs from [ci.job_timeout_minutes].drift-gate = 9"],
        ),
        (
            "an unlisted job and a stale entry",
            &[Swap(SSOT, "drift-gate = 9", "old = 1")],
            &[
                ".github/workflows/mios-ci.yml job 'drift-gate' is not in [ci.job_timeout_minutes]",
                "[ci.job_timeout_minutes].old names no workflow job",
            ],
        ),
        (
            "a caller of a reusable workflow with a timeout",
            &[Swap(GITHUB_CI, "other.yml\n", "other.yml\n    timeout-minutes: 30\n")],
            &[".github/workflows/mios-ci.yml job 'caller' calls a reusable workflow and cannot take timeout-minutes"],
        ),
        ("a workflow without a job", &[Put(".github/workflows/x.yaml", "name: x\n")], &[".github/workflows/x.yaml declares no job the timeout gate can read"]),
        (
            "no job timeouts",
            &[Swap(SSOT, "drift-gate = 9", "")],
            &["[ci.job_timeout_minutes] is missing -- every workflow job needs a timeout from the SSOT, not GitHub's 360-minute default"],
        ),
        (
            "a smoke job that ends before its build",
            &[
                Swap(SSOT, "drift-gate = 9", "drift-gate = 9\nsmoke-test = 8"),
                Put(".github/workflows/smoke.yml", "jobs:\n  smoke-test:\n    timeout-minutes: 8\n"),
            ],
            &["[ci.job_timeout_minutes].smoke-test must exceed [ci.smoke].build_timeout_minutes (8) so the cache store steps still run after the build step stops"],
        ),
    ];

    /// What the check says about the clean tree with `edits`.
    fn checked(edits: &[Edit]) -> Vec<String> {
        let tmp = base();
        run_git(tmp.path(), &["init", "-q"]);
        plant(tmp.path(), edits);
        if tmp.path().join(".git").exists() {
            run_git(tmp.path(), &["add", "-A"]);
        }
        let ctx = Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        };
        said(check(&ctx), tmp.path())
    }

    #[test]
    fn ci_suites_names_every_breach_of_the_registry() {
        let mut table = Rows::default();
        for (name, edits, want) in SUITES {
            table.row(name, &checked(edits), want);
        }
        for bad in [
            "",
            "suite_timeout_s = 0",
            "suite_timeout_s = -5",
            "suite_timeout_s = \"900\"",
            "suite_timeout_s = true",
        ] {
            let said = checked(&[Swap(SSOT, "suite_timeout_s = 60", bad)]);
            table.row(&format!("suite timeout: {bad:?}"), &said, &["[ci].suite_timeout_s must be a positive integer -- without it one hung suite wedges the whole tier"]);
        }
        for bad in ["0", "-1", "\"9\"", "true"] {
            let said = checked(&[Swap(SSOT, "drift-gate = 9", &format!("drift-gate = {bad}"))]);
            let differs = format!(".github/workflows/mios-ci.yml job 'drift-gate' timeout-minutes 9 differs from [ci.job_timeout_minutes].drift-gate = {}", if bad == "true" { "True" } else { bad });
            let mut want = vec!["[ci.job_timeout_minutes].drift-gate must be a positive integer"];
            if bad != "\"9\"" {
                want.push(&differs);
            }
            table.row(&format!("job timeout: {bad}"), &said, &want);
        }
        for bad in [
            "\"\"",
            "\"two packages\"",
            "\"line\\nbreak\"",
            "\"--nogpgcheck\"",
            "42",
        ] {
            let said = checked(&[Swap(SSOT, "\"gcc\"", bad)]);
            table.row(&format!("package {bad}"), &said, &["--dnf-packages: [packages.dev].pkgs must be a list of non-empty argument tokens"]);
        }
        for (bad, why) in [
            (
                "[ci.fedora]\nrepo_excludepkgs = \"dotnet*\"",
                "[ci.fedora.repo_excludepkgs] must be a table",
            ),
            (
                "[ci.fedora.repo_excludepkgs]\n\"bad id\" = [\"x\"]\n[ci.fedora]",
                "[ci.fedora.repo_excludepkgs] has invalid repo id 'bad id'",
            ),
            (
                "[ci.fedora.repo_excludepkgs]\n-r = [\"x\"]\n[ci.fedora]",
                "[ci.fedora.repo_excludepkgs] has invalid repo id '-r'",
            ),
            (
                "[ci.fedora.repo_excludepkgs]\nr = []\n[ci.fedora]",
                "[ci.fedora.repo_excludepkgs].r must list comma-free package patterns",
            ),
            (
                "[ci.fedora.repo_excludepkgs]\nr = [\"a,b\"]\n[ci.fedora]",
                "[ci.fedora.repo_excludepkgs].r must list comma-free package patterns",
            ),
            (
                "[ci.fedora.repo_excludepkgs]\nr = [\"a=b\"]\n[ci.fedora]",
                "[ci.fedora.repo_excludepkgs].r must list comma-free package patterns",
            ),
            (
                "[ci.fedora.repo_excludepkgs]\nr = \"dotnet*\"\n[ci.fedora]",
                "[ci.fedora.repo_excludepkgs].r must be a list of non-empty argument tokens",
            ),
        ] {
            let said = checked(&[
                Swap(SSOT, "[ci.fedora.repo_excludepkgs]", "[other]"),
                Swap(SSOT, "[ci.fedora]", bad),
            ]);
            table.row(
                &format!("excludes: {bad}"),
                &said,
                &[&format!("--dnf-options: {why}")],
            );
        }
        let unreleased = |reference: &str| {
            [
                format!("[image].ref '{reference}'"),
                format!(".devcontainer/Containerfile MIOS_IMAGE_REF '{reference}'"),
            ]
        };
        let target =
            "it is the publication target [image].name 'example/next', which is not yet released";
        let other = "that repository is not in [image].released";
        for (released, reference, why) in [
            ("[\"example/os\"]", "example/os@sha256:0", None),
            ("[\"a:5000/os\"]", "a:5000/os", None),
            ("[\"example/os\"]", "example/next:1", Some(target)),
            ("[\"example/os\"]", "example/old:1", Some(other)),
        ] {
            let said = checked(&[
                Swap(
                    SSOT,
                    "released = [\"example/os\"]",
                    &format!("released = {released}"),
                ),
                Swap(
                    SSOT,
                    "ref = \"example/os:1\"",
                    &format!("ref = \"{reference}\""),
                ),
                Swap(SSOT, "example/os:core", reference),
                Swap(
                    ".devcontainer/devcontainer.json",
                    "example/os:core",
                    reference,
                ),
                Swap(
                    ".devcontainer/run/devcontainer.json",
                    "example/os:core",
                    reference,
                ),
            ]);
            let named = unreleased(reference).map(|label| {
                let why = why.unwrap_or_default();
                format!("{label} does not pull a released image: {why}. Choose from [image].released ['example/os'].")
            });
            let want = match why {
                None => vec![CLEAN],
                Some(_) => named.iter().map(String::as_str).collect(),
            };
            table.row(&format!("pulling {reference}"), &said, &want);
        }
        for bad in [
            "",
            "released = []",
            "released = \"example/os\"",
            "released = [\"\"]",
        ] {
            let said = checked(&[Swap(SSOT, "released = [\"example/os\"]", bad)]);
            table.row(&format!("release record: {bad:?}"), &said, &["[image].released must list the published, verified repositories -- an absent release record is a broken gate, not an open one"]);
        }
        table.done();
    }

    /// Name, planted changes, arguments, exit status, standard output and standard error.
    type Run = (
        &'static str,
        &'static [Edit<'static>],
        &'static [&'static str],
        i32,
        Option<&'static str>,
        Option<&'static str>,
    );

    const NO_MINIMUM: Option<&str> = Some(
        "CPU admission rejected: bootstrap.dev_vm.minimum_cpus must be an integer of at least four",
    );

    const RUNS: &[Run] = &[
        ("the suites of a tier", &[], &["--tier", "unit"], 0, Some("bash\ttests/test-a.sh\npython3\ttools/test_b.py"), None),
        ("a tier joined to its flag", &[], &["--tier=unit"], 0, Some("bash\ttests/test-a.sh\npython3\ttools/test_b.py"), None),
        ("a tier with no suite", &[Swap(SSOT, "[ci.tiers]", "[ci.tiers]\nlint = []")], &["--tier", "lint"], 0, None, None),
        ("an unknown tier", &[], &["--tier", "nope"], 2, None, Some("unknown tier: nope")),
        (
            "the job matrix, in its declared order",
            &[Swap(SSOT, "order = [\"unit\"]\ntimeout_minutes = { unit = 5 }", "order = [\"unit\", \"lint\"]\ntimeout_minutes = { lint = 1, unit = 5 }"), Swap(SSOT, "[ci.tiers]", "[ci.tiers]\nlint = []")],
            &["--matrix"],
            0,
            Some("{\"include\":[{\"tier\":\"unit\",\"timeout_minutes\":5},{\"tier\":\"lint\",\"timeout_minutes\":1}]}"),
            None,
        ),
        ("a job matrix without an order", &[Swap(SSOT, "order = [\"unit\"]", "")], &["--matrix"], 1, None, Some("[ci.tier_matrix].order is absent: no tier matrix")),
        ("the tags of a day", &[], &["--tag-plan", "20300102"], 0, Some("testing\nstable\n20300102"), None),
        ("the tags of today", &[], &["--tag-plan"], 0, Some("testing\nstable\nday"), None),
        ("no testing stream", &[Swap(SSOT, "testing = {", "x = {")], &["--tag-plan"], 1, None, Some("[image.streams] lacks testing: the tag plan needs testing, stable and dated streams")),
        ("no stable stream", &[Swap(SSOT, "stable = {", "x = {")], &["--tag-plan"], 1, None, Some("[image.streams] lacks stable: the tag plan needs testing, stable and dated streams")),
        ("no dated stream", &[Swap(SSOT, "dated = {", "x = {")], &["--tag-plan"], 1, None, Some("[image.streams] lacks dated: the tag plan needs testing, stable and dated streams")),
        ("packages, dependency first and once", &[], &["--dnf-packages"], 0, Some("make git gcc jq"), None),
        ("no extra repository", &[], &["--dnf-repos"], 0, Some(""), None),
        ("excludes per repository, once each", &[], &["--dnf-options"], 0, Some("--setopt=alpha.excludepkgs=x --setopt=vendor-prod.excludepkgs=sdk*,rt*"), None),
        ("the CI image", &[], &["--fedora-image"], 0, Some("example/ci:1"), None),
        ("no repository list", &[Swap(SSOT, "repos = []", "")], &["--dnf-repos"], 1, None, Some("--dnf-repos: [ci.fedora].repos must be a list of non-empty argument tokens")),
        ("no package list", &[Swap(SSOT, "packages = [\"jq\"]", "")], &["--dnf-packages"], 1, None, Some("--dnf-packages: [ci.fedora].packages must be a list of non-empty argument tokens")),
        ("no image", &[Swap(SSOT, "image = \"example/ci:1\"", "")], &["--fedora-image"], 1, None, Some("--fedora-image: [ci.fedora].image must be a list of non-empty argument tokens")),
        ("an unusable exclude", &[Swap(SSOT, "alpha = [\"x\"]", "alpha = [\"a,b\"]")], &["--dnf-options"], 1, None, Some("--dnf-options: [ci.fedora.repo_excludepkgs].alpha must list comma-free package patterns")),
        ("the Python packages", &[], &["--python-packages"], 0, Some("-r requirements.txt pyflakes"), None),
        ("the suite timeout", &[], &["--suite-timeout"], 0, Some("60"), None),
        ("no suite timeout", &[Swap(SSOT, "suite_timeout_s = 60", "")], &["--suite-timeout"], 1, None, Some("[ci].suite_timeout_s is absent or not a positive integer")),
        ("the suites that may skip", &[Swap(SSOT, "[ci.smoke]", "[ci.tool_skips]\nb = \"x\"\na = \"y\"\n[ci.smoke]")], &["--tool-skips"], 0, Some("a\nb"), None),
        ("a clean check", &[], &["--check"], 0, Some(""), Some("[ci-suites] 2 suite(s) registered across 1 tier(s); 0/0 exempt")),
        ("a failed check", &[Swap(SSOT, "suite_timeout_s = 60", "")], &["--check"], 1, Some("[ci].suite_timeout_s must be a positive integer -- without it one hung suite wedges the whole tier"), None),
        ("no registry", &[Put(SSOT, "")], &["--check"], 1, Some(NO_REGISTRY), None),
        ("nothing asked", &[], &[], 2, None, Some(USAGE)),
        ("an allocation without its value", &[], &["--require-cpus"], 2, None, Some("usage: ci-suites.py --require-cpus <allocation>")),
        ("a host check with a value", &[], &["--require-host-cpus", "4"], 2, None, Some("usage: ci-suites.py --require-host-cpus")),
        ("no CPU minimum", &[], &["--require-host-cpus"], 1, None, NO_MINIMUM),
        ("a CPU minimum of true", &[Swap(SSOT, "[ci]", "[bootstrap.dev_vm]\nminimum_cpus = true\n[ci]")], &["--require-host-cpus"], 1, None, NO_MINIMUM),
        ("a quoted CPU minimum", &[Swap(SSOT, "[ci]", "[bootstrap.dev_vm]\nminimum_cpus = \"4\"\n[ci]")], &["--require-host-cpus"], 1, None, NO_MINIMUM),
        ("a CPU minimum of three", &[Swap(SSOT, "[ci]", "[bootstrap.dev_vm]\nminimum_cpus = 3\n[ci]")], &["--require-host-cpus"], 1, None, NO_MINIMUM),
        ("a fractional CPU minimum", &[Swap(SSOT, "[ci]", "[bootstrap.dev_vm]\nminimum_cpus = 4.5\n[ci]")], &["--require-host-cpus"], 1, None, NO_MINIMUM),
    ];

    #[test]
    fn the_program_prints_and_returns_what_its_callers_read() {
        let mut table = Rows::default();
        for (name, edits, args, code, out, err) in RUNS {
            let tmp = base();
            plant(tmp.path(), edits);
            run_git(tmp.path(), &["init", "-q"]);
            run_git(tmp.path(), &["add", "-A"]);
            let args: Vec<_> = args.iter().map(|a| (*a).to_owned()).collect();
            let got = reply(tmp.path(), &args);
            let got = format!("{} {:?} {:?}", got.code, got.out, got.err);
            table.row(name, &[got], &[&format!("{code} {out:?} {err:?}")]);
        }
        let tmp = base();
        plant(tmp.path(), &[Swap(SSOT, "dated_format = \"day\"\n", "")]);
        let today = reply(tmp.path(), &["--tag-plan".to_owned()]).out;
        let today = today.unwrap().rsplit('\n').next().unwrap().to_owned();
        let digits = today.replace(|c: char| c.is_ascii_digit(), "9");
        table.row("the date without a format", &[digits], &["99999999"]);
        table.done();
    }

    /// Name, whether the hierarchy is unified, the process's cgroup, the mounted root, the limit
    /// files, and the CPUs left of eight or why there is no answer.
    type Quota = (
        &'static str,
        bool,
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
        &'static str,
    );

    const QUOTAS: &[Quota] = &[
        ("a parent's quota under a larger child's", true, "/job/child", "/", &[("cpu.max", "max 100000"), ("job/cpu.max", "200000 100000"), ("job/child/cpu.max", "800000 100000")], "2"),
        ("a parent's quota over an unlimited child", true, "/a/b", "/", &[("cpu.max", "250000 100000\n"), ("a/b/cpu.max", "max 100000\n")], "2.5"),
        ("a fraction is kept", true, "/job", "/", &[("job/cpu.max", "350000 100000")], "3.5"),
        ("an affinity under the quota", true, "/job", "/", &[("job/cpu.max", "900000 100000")], "8"),
        ("no limit at all", true, "/job", "/", &[("job/other", "")], "8"),
        ("version one, unlimited at the top", false, "/job", "/", &[("cpu.cfs_quota_us", "-1"), ("cpu.cfs_period_us", "100000"), ("job/cpu.cfs_quota_us", "250000"), ("job/cpu.cfs_period_us", "100000")], "2.5"),
        ("version one below another root", false, "/outer/job", "/outer", &[("job/cpu.cfs_quota_us", "350000\n"), ("job/cpu.cfs_period_us", "100000\n")], "3.5"),
        ("a mount of the process's own subtree", true, "/visible/child", "/visible", &[("cpu.max", "400000 100000"), ("child/cpu.max", "max 100000")], "4"),
        ("a quota that is no pair", true, "/job", "/", &[("job/cpu.max", "bad")], "cannot establish CPU quota at ROOT/cgroup v/job: cpu.max must contain quota and period"),
        ("a quota of zero", true, "/job", "/", &[("job/cpu.max", "0 100000")], "cannot establish CPU quota at ROOT/cgroup v/job: CPU quota and period must be positive"),
        ("a period of zero", true, "/job", "/", &[("job/cpu.max", "400000 0")], "cannot establish CPU quota at ROOT/cgroup v/job: CPU period must be positive"),
        ("a quota that is no number", true, "/job", "/", &[("job/cpu.max", "nan 100000")], "cannot establish CPU quota at ROOT/cgroup v/job: invalid literal for int() with base 10: 'nan'"),
        ("a quota that cannot be read", true, "/job", "/", &[("job/cpu.max/x", "")], "cannot establish CPU quota at ROOT/cgroup v/job: Is a directory (os error 21)"),
        ("version one without a period", false, "/job", "/", &[("job/cpu.cfs_quota_us", "200000")], "cannot establish CPU quota at ROOT/cgroup v/job: CPU quota exists but its period is missing"),
        ("a cgroup directory that is gone", true, "/gone", "/", &[("job/x", "")], "CPU cgroup directory is unavailable: ROOT/cgroup v/gone"),
        ("a controller mounted elsewhere", true, "/job", "/other", &[("job/x", "")], "CPU cgroup limits are not visible; cannot verify the minimum allocation"),
        ("a cgroup outside the root", true, "/../escape", "/", &[("job/x", "")], "CPU cgroup membership is not a rooted kernel path"),
    ];

    /// The vendor minimum, the allocation asked for, the CPUs the host has and the answer.
    const ADMISSIONS: &[(i64, Option<&str>, Cpus, &str)] = &[
        (
            4,
            Some("4"),
            (8, 1),
            "[ci-cpu] minimum=4 requested=4 effective_host=8",
        ),
        (
            4,
            Some("5.5"),
            (13, 2),
            "[ci-cpu] minimum=4 requested=5.5 effective_host=6.5",
        ),
        (
            4,
            None,
            (4, 1),
            "[ci-cpu] minimum=4 requested=host-only effective_host=4",
        ),
        (
            6,
            Some("6"),
            (8, 1),
            "[ci-cpu] minimum=6 requested=6 effective_host=8",
        ),
        (
            6,
            Some("5.5"),
            (8, 1),
            "CPU allocation 5.5 is below required minimum 6",
        ),
        (
            4,
            Some("2"),
            (8, 1),
            "CPU allocation 2 is below required minimum 4",
        ),
        (
            4,
            Some("3.999"),
            (8, 1),
            "CPU allocation 3.999 is below required minimum 4",
        ),
        (
            4,
            Some("nan"),
            (8, 1),
            "CPU allocation must be a finite positive number",
        ),
        (
            4,
            Some("-4"),
            (8, 1),
            "CPU allocation must be a finite positive number",
        ),
        (
            4,
            Some("4;not-a-command"),
            (8, 1),
            "CPU allocation must be a finite positive number",
        ),
        (
            4,
            Some(""),
            (8, 1),
            "CPU allocation must be a finite positive number",
        ),
        (
            4,
            Some("4"),
            (2, 1),
            "effective host CPU capacity 2 is below required minimum 4",
        ),
        (
            4,
            None,
            (3, 1),
            "effective host CPU capacity 3 is below required minimum 4",
        ),
        (
            4,
            None,
            (3999, 1000),
            "effective host CPU capacity 3.999 is below required minimum 4",
        ),
    ];

    #[test]
    fn cpu_admission_counts_the_strictest_quota_and_fails_on_a_hidden_one() {
        let mut table = Rows::default();
        for (name, unified, member, mounted, limits, want) in QUOTAS {
            let tmp = tree(&[]);
            for (path, body) in *limits {
                write(tmp.path(), &format!("cgroup v/{path}"), body);
            }
            let root = tmp.path().to_str().unwrap();
            let (cgroup, kind) = match unified {
                true => (format!("0::{member}"), "cgroup2 cgroup rw"),
                false => (
                    format!("4:cpu,cpuacct:{member}"),
                    "cgroup cgroup rw,cpu,cpuacct",
                ),
            };
            let mounts = format!("junk\n1 0 0:1 / /tmp rw - tmpfs tmpfs rw\n42 35 0:29 {mounted} {root}/cgroup\\040v rw - {kind}\n");
            let got = cgroup_quota(&cgroup, &mounts);
            let got = got.map_or_else(|e| e, |quota| general(capacity(quota, 8)));
            table.row(name, &[got.replace(root, "ROOT")], &[want]);
        }
        let unseen = cgroup_quota("0::/a", "").unwrap_err();
        table.row(
            "no mount at all",
            &[unseen],
            &["CPU cgroup limits are not visible; cannot verify the minimum allocation"],
        );
        let torn = cgroup_quota("0:", "").unwrap_err();
        table.row(
            "a torn membership",
            &[torn],
            &["cannot establish CPU cgroup membership: malformed line '0:'"],
        );
        let escaped =
            cgroup_quota("0::/../escape", "1 0 0:1 / /c rw - cgroup2 cgroup rw").unwrap_err();
        table.row(
            "a membership outside the root",
            &[escaped],
            &["CPU cgroup membership is not a rooted kernel path"],
        );
        for (minimum, requested, host, want) in ADMISSIONS {
            let ssot = format!("[bootstrap.dev_vm]\nminimum_cpus = {minimum}\n");
            let tmp = tree(&[(SSOT, &ssot)]);
            let got = admit(tmp.path(), *requested, || Ok(*host)).unwrap_or_else(|e| e);
            table.row(&format!("{requested:?} of {host:?}"), &[got], &[want]);
        }
        table.done();
    }
}
