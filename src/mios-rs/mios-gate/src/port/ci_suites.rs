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

fn rx(pattern: &str) -> Res<Regex> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

fn truthy(value: &Value) -> bool {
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
fn set<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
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

fn list_tier(root: &Path, ci: &Table, tier: &str) -> Res<i32> {
    let reg = registry(root, ci)?;
    let known = reg.tiers.iter().any(|(t, _)| t == tier)
        || reg.globs.iter().any(|g| g.tier.as_deref() == Some(tier));
    if !known {
        eprintln!("unknown tier: {tier}");
        return Ok(2);
    }
    for (path, _) in reg.suites.iter().filter(|(_, t)| *t == tier) {
        let python = path.ends_with(".py");
        println!("{}\t{path}", if python { "python3" } else { "bash" });
    }
    Ok(0)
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

fn matrix(ci: &Table) -> Res<i32> {
    let bad = matrix_violations(ci)?;
    if !bad.is_empty() {
        eprintln!("{}", bad.join("\n"));
        return Ok(1);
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
    println!("{{\"include\":[{}]}}", rows.join(","));
    Ok(0)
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
        if !owner.as_str().is_some_and(|o| suites.contains_key(o)) {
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

/// Every way a dev Containerfile stops being [image].ref plus wiring.
fn devcontainer_violations(body: &str, image_ref: &str) -> Res<Vec<String>> {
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
    let default = before.iter().find(|line| arg.is_match(line));
    let default = default.and_then(|line| line.split_once('='));
    let default = default.map(|(_, value)| unquoted(value.trim()));
    if default != Some(image_ref) {
        out.push(format!(
            "devcontainer ARG MIOS_IMAGE_REF default {} differs from [image].ref {}",
            default.map_or_else(|| "None".to_owned(), repr_str),
            repr_str(image_ref)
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
                        "devcontainer RUN installs {}; install it in the OS image pipeline",
                        repr_str(hit.as_str())
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The dev Containerfile's `ARG MIOS_IMAGE_REF=` default.
fn devcontainer_default(body: &str) -> Res<Option<String>> {
    let found = rx(r"(?im)^\s*ARG\s+MIOS_IMAGE_REF=(\S+)")?.captures(body);
    Ok(found.map(|hit| hit[1].trim_matches(['\'', '"']).to_owned()))
}

/// An OCI reference without its digest or tag.
fn repository(image_ref: &str) -> &str {
    let name = image_ref.split('@').next().unwrap_or_default();
    match name.rsplit_once(':') {
        Some((head, tag)) if !tag.contains('/') => head,
        _ => name,
    }
}

/// [image].ref and the dev Containerfile's default must pull a repository that [image].released
/// records as published and verified: [image].name may be a target nothing is published to yet.
fn release_violations(image: &Table, dev_default: Option<&str>) -> Vec<String> {
    let released = image.get("released").and_then(Value::as_array);
    let released: Option<Vec<&str>> =
        released.and_then(|list| list.iter().map(Value::as_str).collect());
    let Some(released) = released.filter(|r| !r.is_empty() && !r.contains(&"")) else {
        return vec!["[image].released must list the published, verified repositories -- an absent release record is a broken gate, not an open one".into()];
    };
    let image_ref = image.get("ref").and_then(Value::as_str).unwrap_or_default();
    let mut out = Vec::new();
    for (label, wanted) in [
        ("[image].ref".to_owned(), Some(image_ref)),
        (
            format!("{DEV_CONTAINERFILE} ARG MIOS_IMAGE_REF default"),
            dev_default,
        ),
    ] {
        let Some(wanted) = wanted.filter(|w| !released.contains(&repository(w))) else {
            continue;
        };
        let why = if image.get("name").and_then(Value::as_str) == Some(repository(wanted)) {
            "it is the publication target [image].name, which is not yet released"
        } else {
            "that repository is not in [image].released"
        };
        out.push(format!(
            "{label} {} does not pull a released image: {why}",
            repr_str(wanted)
        ));
    }
    out
}

/// The repo's dev Containerfile against the SSOT, and the local build's layering.
fn devcontainer_check(root: &Path, ssot: &Table) -> Res<Vec<String>> {
    let image = sub(ssot, "image")?;
    let Some(image_ref) = set(&image, "ref") else {
        return Ok(vec![
            "[image].ref is empty -- the dev container has no image to be".into(),
        ]);
    };
    let path = root.join(DEV_CONTAINERFILE);
    if !path.is_file() {
        return Ok(vec![format!("{DEV_CONTAINERFILE} is missing")]);
    }
    let body = text(&path)?;
    let mut out = devcontainer_violations(&body, &show(image_ref))?;
    let default = devcontainer_default(&body)?;
    out.extend(release_violations(&image, default.as_deref()));
    let images = sub(&sub(ssot, "build")?, "images")?;
    let args = sub(&sub(&images, "devcontainer")?, "build_args")?;
    let base = args.get("MIOS_IMAGE_REF");
    let named = base.and_then(Value::as_str) == Some("build.images.os");
    if !named || set(&sub(&images, "os")?, "tag_key").is_none() {
        out.push(format!("[build.images.devcontainer].build_args.MIOS_IMAGE_REF {} does not name the os target (build.images.os, which carries its tag): a local dev build would not layer on the image it built", show_repr(base)));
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
    // `usable` is the affinity, or a smaller quota rounded down: then the quota itself is exact.
    Ok(quota
        .filter(|(quota, period)| quota / period <= usable)
        .unwrap_or((usable, 1)))
}

fn admit(root: &Path, requested: Option<&str>) -> Res<String> {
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
    let available = effective_cpus()?;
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
fn require_cpus(root: &Path, requested: Option<&str>) -> i32 {
    match admit(root, requested) {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(e) => {
            eprintln!("CPU admission rejected: {e}");
            1
        }
    }
}

// ---- The program ----

/// The image tags CI publishes, from [image.streams].
fn tag_plan(ssot: &Table, date: Option<&String>) -> Res<i32> {
    const STREAMS: [&str; 3] = ["testing", "stable", "dated"];
    let streams = sub(&sub(ssot, "image")?, "streams")?;
    let tag = |stream: &str| set(streams.get(stream)?.as_table()?, "tag");
    let missing: Vec<_> = STREAMS.into_iter().filter(|s| tag(s).is_none()).collect();
    if !missing.is_empty() {
        eprintln!(
            "[image.streams] lacks {}: the tag plan needs testing, stable and dated streams",
            missing.join(", ")
        );
        return Ok(1);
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
    println!("{}", tags.collect::<Res<Vec<_>>>()?.join("\n"));
    Ok(0)
}

fn run(root: &Path, args: &[String]) -> Res<i32> {
    let given = |flag: &str| args.iter().any(|a| a == flag);
    let (ssot, ci) = load(root)?;
    if ci.is_empty() {
        println!("{NO_REGISTRY}");
        return Ok(1);
    }
    if given("--matrix") {
        return matrix(&ci);
    }
    if given("--tag-plan") {
        return tag_plan(&ssot, args.iter().find(|a| *a != "--tag-plan"));
    }
    if given("--check") {
        let (found, summary) = coverage(root, &ssot, &ci)?;
        println!("{}", found.join("\n"));
        if found.is_empty() {
            eprintln!("[ci-suites] {summary}");
        }
        return Ok(i32::from(!found.is_empty()));
    }
    if given("--python-packages") {
        let python = sub(&ci, "python")?;
        let files = list(&python, "requirements")?;
        let mut out: Vec<_> = files.iter().map(|f| format!("-r {f}")).collect();
        out.extend(list(&python, "packages")?);
        println!("{}", out.join(" "));
        return Ok(0);
    }
    if let Some(option) = FEDORA_OPTIONS.into_iter().find(|o| given(o)) {
        let out = fedora_arguments(&ssot, &ci, option).map_err(|e| format!("{option}: {e}"))?;
        println!("{}", out.join(" "));
        return Ok(0);
    }
    if given("--suite-timeout") {
        let seconds = positive(ci.get("suite_timeout_s"))
            .ok_or("[ci].suite_timeout_s is absent or not a positive integer")?;
        println!("{seconds}");
        return Ok(0);
    }
    if given("--tool-skips") {
        let skips = sub(&ci, "tool_skips")?;
        let skips: Vec<_> = sorted(&skips).into_keys().map(String::as_str).collect();
        println!("{}", skips.join("\n"));
        return Ok(0);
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
    eprintln!("{USAGE}");
    Ok(2)
}

fn tool(args: &[String]) -> i32 {
    let named = ["MIOS_DRIFT_ROOT", "MIOS_ROOT"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|root| !root.is_empty())
        .map(PathBuf::from);
    let root = named.or_else(|| std::env::current_dir().ok());
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    let given = |flag: &str| args.iter().any(|a| a == flag);
    match args {
        [only] if only == "--require-host-cpus" => return require_cpus(&root, None),
        _ if given("--require-host-cpus") => {
            eprintln!("usage: ci-suites.py --require-host-cpus");
            return 2;
        }
        [flag, requested] if flag == "--require-cpus" => {
            return require_cpus(&root, Some(requested));
        }
        _ if given("--require-cpus") => {
            eprintln!("usage: ci-suites.py --require-cpus <allocation>");
            return 2;
        }
        _ => {}
    }
    run(&root, args).unwrap_or_else(|e| {
        eprintln!("{e}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CI: &str = r#"
[image]
ref = "example/os:1"
released = ["example/os"]
[build.images.os]
tag_key = "tag"
[build.images.devcontainer.build_args]
MIOS_IMAGE_REF = "build.images.os"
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
[ci.job_timeout_minutes]
drift-gate = 9
[ci.fedora]
image = "example/ci:1"
repos = []
package_sets = ["dev"]
packages = ["jq"]
"#;
    const WORKFLOW: &str = "jobs:
  drift-gate:
    container:
      image: example/ci:1
    timeout-minutes: 9
    steps:
      - name: suites
        run: |
          bash tests/run-suites.sh unit
";

    fn tree(ssot: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let containerfile = "ARG MIOS_IMAGE_REF=example/os:1\nFROM ${MIOS_IMAGE_REF}\n";
        for (path, body) in [
            ("usr/share/mios/mios.toml", ssot),
            (GITHUB_CI, WORKFLOW),
            (FORGEJO_CI, WORKFLOW),
            (DEV_CONTAINERFILE, containerfile),
            ("tests/run-suites.sh", "python3 tools/ci-suites.py\n"),
            ("tests/test-a.sh", ""),
            ("tools/test_b.py", ""),
        ] {
            write(tmp.path(), path, body);
        }
        git(tmp.path(), &["init", "-q"]);
        tmp
    }

    fn write(root: &Path, path: &str, body: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn git(root: &Path, args: &[&str]) {
        let git = Command::new("git").arg("-C").arg(root).args(args).status();
        assert!(git.unwrap().success());
    }

    fn checked(root: &Path) -> Check {
        git(root, &["add", "-A"]);
        check(&Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        })
    }

    #[test]
    fn a_registered_tree_is_clean() {
        let tmp = tree(CI);
        let found = checked(tmp.path());
        assert_eq!(found.findings, [""; 0]);
        assert_eq!(found.cannot_run, None);
        assert_eq!(
            found.summary,
            "2 suite(s) registered across 1 tier(s); 0/0 exempt"
        );
    }

    #[test]
    fn unregistered_misdeclared_and_unrun_suites_are_named() {
        let tmp = tree(
            &CI.replace("\"tests/test-a.sh\"]", "\"tests/gone.sh\"]")
                .replace("gcc\", \"make\"]", "gcc\"]\nenable = false")
                .replace("drift-gate = 9", "drift-gate = 8\nold = 1"),
        );
        write(tmp.path(), "usr/lib/test_hidden.py", "");
        let off = WORKFLOW.replace("- name: suites", "- if: false");
        write(tmp.path(), FORGEJO_CI, &off);
        assert_eq!(
            checked(tmp.path()).findings,
            [
                "[ci.tiers].unit lists tests/gone.sh, which does not exist",
                "tests/test-a.sh is tracked but runs in no tier and is not exempt",
                "usr/lib/test_hidden.py is a tracked test file that no tier or glob claims and is not in [ci.exempt] or [ci.unclaimed]",
                ".forgejo/workflows/build-mios.yml has no live 'run:' step at all -- parity is read off executed commands, not off the file's text",
                ".forgejo/workflows/build-mios.yml never runs the 'unit' tier",
                "--dnf-packages: [ci.fedora] requires disabled [packages.dev]",
                ".github/workflows/mios-ci.yml job 'drift-gate' timeout-minutes 9 differs from [ci.job_timeout_minutes].drift-gate = 8",
                "[ci.job_timeout_minutes].old names no workflow job",
            ]
        );
    }

    #[test]
    fn a_number_in_the_matrix_order_names_no_tier() {
        let ci = "tiers.1 = []\ntier_matrix = { order = [1], timeout_minutes = { 1 = 5 } }";
        assert_eq!(
            matrix_violations(&ci.parse().unwrap()).unwrap(),
            [
                "[ci.tier_matrix].order [1] must name each [ci.tiers] tier ['1'] once",
                "[ci.tier_matrix].timeout_minutes.1 is not a positive integer: ci suite timeout",
            ]
        );
    }

    #[test]
    fn an_unreadable_registry_or_index_is_not_clean() {
        let tmp = tree("ci = [");
        assert!(checked(tmp.path()).cannot_run.is_some());
        let tmp = tree(CI);
        std::fs::remove_dir_all(tmp.path().join(".git")).unwrap();
        let found = check(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        });
        assert!(found.findings[0].starts_with("cannot enumerate tracked suites: git ls-files"));
    }

    #[test]
    fn packages_resolve_dependency_first_and_once() {
        let ssot: Table = CI.parse().unwrap();
        let ci = sub(&ssot, "ci").unwrap();
        assert_eq!(
            fedora_arguments(&ssot, &ci, "--dnf-packages").unwrap(),
            ["make", "git", "gcc", "jq"]
        );
        let ssot: Table = CI
            .replace("\"git\"]", "\"git\"]\nrequires_sections = [\"dev\"]")
            .parse()
            .unwrap();
        assert_eq!(
            fedora_arguments(&ssot, &ci, "--dnf-packages").unwrap_err(),
            "cyclic package section dependency: dev -> base -> dev"
        );
    }

    #[test]
    fn a_dev_container_is_the_image_plus_wiring() {
        let body = "ARG MIOS_IMAGE_REF=other\nFROM ${MIOS_IMAGE_REF}\nCOPY a /a\nRUN set -e; \\\n  # why\n  dnf -y install jq\n";
        assert_eq!(
            devcontainer_violations(body, "example/os:1").unwrap(),
            [
                "devcontainer ARG MIOS_IMAGE_REF default 'other' differs from [image].ref 'example/os:1'",
                "devcontainer brings files into the image ('COPY a /a'); it adds only wiring",
                "devcontainer RUN installs 'dnf -y install'; install it in the OS image pipeline",
            ]
        );
    }

    /// The checkout's own dev container, then one break at a time.
    #[test]
    fn the_dev_container_pulls_a_released_image_and_adds_only_wiring() {
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
        let real = ssot(repo).unwrap().as_table().unwrap().clone();
        assert!(devcontainer_check(repo, &real).unwrap().is_empty());
        let body = text(&repo.join(DEV_CONTAINERFILE)).unwrap();
        let mut image = sub(&real, "image").unwrap();
        let image_ref = image["ref"].as_str().unwrap().to_owned();
        let target = "ghcr.io/example/next";
        image.insert("name".into(), target.into());
        let with = |key: &str, value: Value| {
            let mut image = image.clone();
            image.insert(key.into(), value);
            image
        };
        let mut unrecorded = image.clone();
        unrecorded.remove("released");
        let from = "FROM ${MIOS_IMAGE_REF}";
        let stale = image_ref.replace(":latest", ":0.2.4");
        let next = format!("{target}:latest");
        let digest = format!("{target}@sha256:{}", "0".repeat(64));
        let ports = "registry.example:5000/mios";
        for (image, body, why) in [
            (&image, body.clone() + "RUN dnf install -y htop\n", "RUN installs"),
            (&image, body.clone() + "RUN rpm -Uvh https://example.invalid/x.rpm\n", "RUN installs"),
            (&image, body.clone() + "RUN rustup-init -y\n", "RUN installs"),
            (&image, body.clone() + "COPY usr/ /usr/\n", "brings files into the image"),
            (&image, body.replace(from, &format!("FROM {image_ref}")), "is not FROM"),
            (&image, body.replace(&image_ref, &stale), "differs from [image].ref"),
            (&image, body.replace(&image_ref, &next), "ARG MIOS_IMAGE_REF default 'ghcr.io/example/next:latest' does not pull a released image: it is the publication target"),
            (&with("ref", next.as_str().into()), body.clone(), "[image].ref 'ghcr.io/example/next:latest' does not pull a released image: it is the publication target"),
            (&with("ref", digest.into()), body.clone(), "it is the publication target"),
            (&with("ref", ports.into()), body.clone(), "that repository is not in"),
            (&with("released", Value::Array(vec![])), body.clone(), "released must list"),
            (&with("released", target.into()), body.clone(), "released must list"),
            (&unrecorded, body.clone(), "released must list"),
        ] {
            let tmp = tree(CI);
            write(tmp.path(), DEV_CONTAINERFILE, &body);
            let mut settings = real.clone();
            settings.insert("image".into(), image.clone().into());
            let out = devcontainer_check(tmp.path(), &settings).unwrap();
            assert!(out.iter().any(|v| v.contains(why)), "{why}: {out:?}");
        }
        // Recording the target as released is what lets both move to it.
        let mut moved = with("ref", next.as_str().into());
        moved.insert("released".into(), Value::Array(vec![target.into()]));
        assert!(release_violations(&moved, Some(&next)).is_empty());
        assert_eq!(
            (repository(ports), repository("a/b:1@sha256:0")),
            (ports, "a/b")
        );
    }

    #[test]
    fn the_strictest_visible_ancestor_quota_counts_and_a_hidden_one_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "cpu.max", "250000 100000\n");
        write(tmp.path(), "a/b/cpu.max", "max 100000\n");
        let mount = format!("1 0 0:1 / {} rw - cgroup2 cgroup2 rw", tmp.path().display());
        assert_eq!(cgroup_quota("0::/a/b", &mount), Ok(Some((250000, 100000))));
        assert_eq!(general((250000, 100000)), "2.5");
        write(tmp.path(), "v 1/job/cpu.cfs_quota_us", "350000\n");
        write(tmp.path(), "v 1/job/cpu.cfs_period_us", "100000\n");
        let v1 = format!(
            "1 0 0:1 /outer {}/v\\0401 rw - cgroup cgroup rw,cpu,cpuacct",
            tmp.path().display()
        );
        assert_eq!(
            cgroup_quota("4:cpu,cpuacct:/outer/job", &v1),
            Ok(Some((350000, 100000)))
        );
        write(tmp.path(), "a/cpu.max", "0 100000\n");
        assert_eq!(
            cgroup_quota("0::/a", &mount).unwrap_err(),
            format!(
                "cannot establish CPU quota at {}/a: CPU quota and period must be positive",
                tmp.path().display()
            )
        );
        assert_eq!(
            cgroup_quota("0::/a", "").unwrap_err(),
            "CPU cgroup limits are not visible; cannot verify the minimum allocation"
        );
    }

    #[test]
    fn an_allocation_below_the_vendor_minimum_is_rejected() {
        let tmp = tree("[bootstrap.dev_vm]\nminimum_cpus = 4\n");
        assert_eq!(
            admit(tmp.path(), Some("3.99")).unwrap_err(),
            "CPU allocation 3.99 is below required minimum 4"
        );
        assert_eq!(
            admit(tmp.path(), Some("-4")).unwrap_err(),
            "CPU allocation must be a finite positive number"
        );
    }
}
