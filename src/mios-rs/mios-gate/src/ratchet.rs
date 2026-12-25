// AI-hint: Compare shrink-only ceilings with the immutable baseline, with explicit generated budgets and bounded operational capacities declared in SSOT.
// AI-related: usr/share/mios/mios.toml, src/mios-rs/mios-gate/tests/ratchet.rs, automation/98-drift-checks.sh

use crate::Report;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

const CHECK: &str = "ratchet-direction";
const SSOT: &str = "usr/share/mios/mios.toml";
const TOOLING_LINES: &str = "legibility.max_tooling_python_lines";

/// Sections whose numeric keys are ratchets even when the key name only
/// CONTAINS `max_`/`ceiling` rather than starting or ending with it.
///
/// `section` is the text before the first dot, so a dotted entry could never
/// match, and an entry naming no mios.toml table never matches either. The test
/// below rejects both shapes.
const RATCHET_SECTIONS: [&str; 14] = [
    "docs",
    "legibility",
    "resolver",
    "tasks",
    "ci",
    "tests",
    "ssot_consumers",
    "ssot_tables",
    "unit_projection",
    "ai_tag",
    "rust",
    "drift",
    "sandbox",
    "build",
];

fn report(ok: bool, summary: String, findings: Vec<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary,
        findings,
    }
}

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

fn is_ceiling_key(key: &str, section: &str) -> bool {
    if key.starts_with("max_") || key.starts_with("stay_max_") || key.ends_with("_ceiling") {
        return true;
    }
    RATCHET_SECTIONS.contains(&section)
        && (key.contains("max_") || key.contains("stay_max_") || key.contains("ceiling"))
}

/// Every numeric ceiling in the table, keyed by its dotted path.
fn ceilings(v: &toml::Value, prefix: &str, out: &mut BTreeMap<String, f64>) {
    let Some(table) = v.as_table() else { return };
    for (k, val) in table {
        let full = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        let section = full.split('.').next().unwrap_or("");
        let num = val
            .as_integer()
            .map(|i| i as f64)
            .or_else(|| val.as_float());
        match num {
            Some(n) if is_ceiling_key(k, section) => {
                out.insert(full, n);
            }
            _ => ceilings(val, &full, out),
        }
    }
}

/// Ceilings SSOT declares are generated budgets rather than shrink-only
/// ratchets. Each carries a reason; a bare name would make this a silent skip,
/// which is the shape this binary exists to refuse.
fn exempt(ssot: &toml::Value) -> (BTreeMap<String, String>, Vec<String>) {
    let mut map = BTreeMap::new();
    let mut findings = Vec::new();
    // A TABLE of key -> reason, deliberately not an array of inline tables: that
    // shape renders differently in the two resolver twins, and its registered
    // divergence set is a shrink-only 12 that a thirteenth key breaches
    // (check_resolver_differential_parity). Law 13 costs a shape here.
    let Some(rows) = ssot
        .get("drift")
        .and_then(|d| d.get("generated_ceilings"))
        .and_then(|v| v.as_table())
    else {
        return (map, findings);
    };
    for (key, val) in rows {
        let reason = val.as_str().unwrap_or("").trim();
        if reason.is_empty() {
            findings.push(format!(
                "[drift.generated_ceilings] '{key}' carries no `reason` -- an exemption \
                 without one is a silent skip"
            ));
        }
        map.insert(key.clone(), reason.to_string());
    }
    (map, findings)
}

/// Operational capacities may scale within an explicitly reviewed SSOT bound.
/// The bound itself cannot rise against the immutable comparison baseline.
fn capacities(ssot: &toml::Value) -> (BTreeMap<String, f64>, Vec<String>) {
    let mut limits = BTreeMap::new();
    let mut findings = Vec::new();
    let Some(value) = ssot.get("drift").and_then(|v| v.get("bounded_capacities")) else {
        return (limits, findings);
    };
    let Some(rows) = value.as_table() else {
        return (
            limits,
            vec!["[drift.bounded_capacities] must be a table".into()],
        );
    };
    for (key, value) in rows {
        let limit = value
            .get("limit")
            .and_then(toml::Value::as_integer)
            .filter(|n| *n > 0);
        let reason = value
            .get("reason")
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .trim();
        let valid_keys = value
            .as_table()
            .is_some_and(|v| v.keys().all(|k| k == "limit" || k == "reason"));
        match limit {
            Some(limit) if !reason.is_empty() && valid_keys => {
                limits.insert(key.clone(), limit as f64);
            }
            _ => findings.push(format!(
                "bounded capacity '{key}' requires a positive integer limit and a reason"
            )),
        }
    }
    (limits, findings)
}

/// The commit the ceilings are compared against.
///
/// `MIOS_RATCHET_BASE` wins, then the merge base with the default branch. HEAD
/// is the last resort and is named in the summary, because comparing a clean
/// checkout against its own HEAD compares a file with itself.
fn resolve_baseline(root: &Path) -> String {
    if let Ok(explicit) = std::env::var("MIOS_RATCHET_BASE") {
        if !explicit.trim().is_empty() {
            let explicit = explicit.trim();
            let commitish = format!("{explicit}^{{commit}}");
            if let Ok(output) = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["rev-parse", "--verify", &commitish])
                .output()
            {
                if output.status.success() {
                    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    if !sha.is_empty() {
                        return sha;
                    }
                }
            }
            return explicit.to_string();
        }
    }
    for base in ["origin/main", "main", "origin/master", "master"] {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["merge-base", "HEAD", base])
            .output();
        if let Ok(o) = out {
            if o.status.success() {
                let sha = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if !sha.is_empty() {
                    return sha;
                }
            }
        }
    }
    "HEAD".to_string()
}

/// A self-comparison must say so in the line a reader trusts.
fn describe_baseline(b: &str) -> String {
    if b == "HEAD" {
        "HEAD (NO merge base found -- this compares the worktree against its own \
         parent, so a committed raise passes; see task_983)"
            .to_string()
    } else if b.len() >= 12 {
        format!("the merge base {}", &b[..12])
    } else {
        format!("the merge base {b}")
    }
}

fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|err| format!("git {args:?}: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn tooling_lines(
    paths: Vec<u8>,
    ai_prefixes: &[&str],
    mut read: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<usize, String> {
    let paths = String::from_utf8(paths)
        .map_err(|_| "Git listed a path that is not valid UTF-8".to_string())?;
    let mut lines = 0;
    for path in paths.split_terminator('\0') {
        let name = path.rsplit('/').next().unwrap_or(path);
        // Same subjects as the legibility census, including its test exclusion.
        if !name.ends_with(".py")
            || name.starts_with("test_")
            || name.starts_with("test-")
            || ai_prefixes.iter().any(|prefix| path.starts_with(prefix))
        {
            continue;
        }
        let bytes = read(path)?;
        let header = String::from_utf8_lossy(&bytes[..bytes.len().min(600 * 4)]);
        let header = header.chars().take(600).collect::<String>().to_uppercase();
        if !(header.contains("GENERATED") && header.contains("DO NOT EDIT")) {
            lines += bytes.iter().filter(|&&byte| byte == b'\n').count();
        }
    }
    Ok(lines)
}

fn is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> Result<bool, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .output()
        .map_err(|err| format!("git merge-base --is-ancestor {ancestor} {descendant}: {err}"))?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "git merge-base --is-ancestor {ancestor} {descendant}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

fn merge_base(root: &Path, left: &str, right: &str) -> Result<String, String> {
    let bytes = git_bytes(root, &["merge-base", left, right])?;
    let value = String::from_utf8(bytes)
        .map_err(|_| "Git returned a non-UTF-8 merge-base commit".to_string())?;
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("git merge-base {left} {right} returned no commit"));
    }
    Ok(value.to_string())
}

fn tooling_tree_lines(root: &Path, commit: &str, prefixes: &[&str]) -> Result<usize, String> {
    tooling_lines(
        git_bytes(root, &["ls-tree", "-r", "-z", "--name-only", commit])?,
        prefixes,
        |path| git_bytes(root, &["cat-file", "blob", &format!("{commit}:{path}")]),
    )
}

/// Python added by an upstream merge belongs to that base's budget. Find the
/// first-parent merge chain that imported `baseline` and compare the newest
/// imported parent with the branch point before that import. A non-merged
/// target (the normal PR case) contributes no inherited delta.
fn merged_tooling_growth(root: &Path, baseline: &str, prefixes: &[&str]) -> Result<usize, String> {
    let output = git_bytes(root, &["rev-list", "--first-parent", "--merges", "HEAD"])?;
    let merges = String::from_utf8(output)
        .map_err(|_| "Git returned a non-UTF-8 first-parent merge list".to_string())?;
    let mut candidates = Vec::new();
    for merge in merges.lines() {
        // Merges already contained by the target branch are its own history,
        // not growth imported by this branch.
        if is_ancestor(root, merge, baseline)? {
            continue;
        }
        let row = git_bytes(root, &["rev-list", "--parents", "-n", "1", merge])?;
        let row = String::from_utf8(row)
            .map_err(|_| "Git returned non-UTF-8 merge parents".to_string())?;
        let parents: Vec<_> = row.split_whitespace().collect();
        if parents.len() < 3 {
            continue;
        }
        let (first, imported) = (parents[1], parents[2]);
        if is_ancestor(root, baseline, first)? || !is_ancestor(root, imported, baseline)? {
            continue;
        }
        candidates.push((first.to_string(), imported.to_string()));
    }
    let Some((first, imported)) = candidates.last() else {
        return Ok(0);
    };
    let fork = merge_base(root, first, imported)?;
    let at_fork = tooling_tree_lines(root, &fork, prefixes)?;
    let at_import = tooling_tree_lines(root, &candidates[0].1, prefixes)?;
    Ok(at_import.saturating_sub(at_fork))
}

fn tooling_growth(
    root: &Path,
    baseline: &str,
    legibility: &toml::Value,
    cap: f64,
) -> Result<Option<(usize, usize, f64)>, String> {
    let prefixes: Vec<_> = legibility
        .get("python_ai_plane_prefixes")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .collect();
    let headroom = legibility
        .get("ratchet_headroom_lines_pct")
        .and_then(toml::Value::as_integer)
        .unwrap_or(0);
    let limit = cap + (cap * headroom.max(0) as f64 / 100.0).floor();
    let current = tooling_lines(
        git_bytes(root, &["ls-files", "--deduplicate", "-z"])?,
        &prefixes,
        |path| match std::fs::read(root.join(path)) {
            Ok(bytes) => Ok(bytes),
            // Git still lists a tracked worktree deletion until it is staged.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(format!("{path}: {err}")),
        },
    )?;
    if current as f64 <= limit {
        return Ok(None);
    }
    if baseline == "HEAD" {
        return Err(format!(
            "{current} tooling Python lines exceed {limit}, but no merge base is available to attribute the growth"
        ));
    }
    // CI can supply an upstream tip that the branch has not merged. Credit
    // only the upstream ancestry actually present in HEAD.
    let inherited = merge_base(root, "HEAD", baseline)?;
    let inherited_lines = tooling_tree_lines(root, &inherited, &prefixes)?;
    let imported_growth = merged_tooling_growth(root, baseline, &prefixes)?;
    let adjusted_limit = limit + imported_growth as f64;
    Ok(Some((current, inherited_lines, adjusted_limit)))
}

pub fn check(root: &Path) -> Report {
    let rel = SSOT;
    let path = root.join(rel);
    if !path.is_file() {
        return cannot_run(format!(
            "{rel} is missing from the worktree -- no ceiling was read"
        ));
    }
    if !root.join(".git").exists() {
        return cannot_run(format!(
            "{} is not a checkout, so there is no baseline to compare against",
            root.display()
        ));
    }

    // WHICH commit to compare against is the whole gate: HEAD is the worktree's
    // own parent, so a clean checkout compares a file with itself.
    let baseline = resolve_baseline(root);
    let compared_to = baseline.clone();

    let out = match Command::new("git")
        .args(["-C"])
        .arg(root)
        .args(["show", &format!("{baseline}:{rel}")])
        .output()
    {
        Ok(o) => o,
        Err(e) => return cannot_run(format!("git could not be run in {} ({e})", root.display())),
    };
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if detail.is_empty() {
            "no message".into()
        } else {
            detail
        };
        return cannot_run(format!(
            "git could not read {baseline}:{rel} ({detail}) -- no ceiling was compared"
        ));
    }

    let Ok(head_text) = String::from_utf8(out.stdout) else {
        return cannot_run(format!("HEAD:{rel} is not valid UTF-8"));
    };
    let Ok(head_val) = head_text.parse::<toml::Value>() else {
        return cannot_run(format!(
            "the committed HEAD:{rel} does not parse -- the SSOT in HEAD is broken"
        ));
    };
    let Ok(work_text) = std::fs::read_to_string(&path) else {
        return cannot_run(format!("{rel} could not be read"));
    };
    let Ok(work_val) = work_text.parse::<toml::Value>() else {
        return cannot_run(format!("{rel} does not parse"));
    };

    let (mut work, mut head) = (BTreeMap::new(), BTreeMap::new());
    ceilings(&work_val, "", &mut work);
    ceilings(&head_val, "", &mut head);
    // Zero on either side means nothing was compared, whatever a later loop says.
    if work.is_empty() {
        return cannot_run(format!(
            "{rel} declares no shrink-only ceiling, so no direction was checked"
        ));
    }
    if head.is_empty() {
        return cannot_run(format!(
            "HEAD:{rel} declares no shrink-only ceiling, so no direction was checked"
        ));
    }

    let (exempted, mut findings) = exempt(&work_val);
    let (bounded, policy_findings) = capacities(&work_val);
    let (old_bounded, _) = capacities(&head_val);
    findings.extend(policy_findings);
    let mut tooling_note = String::new();
    if let (Some(cap), Some(legibility)) = (work.get(TOOLING_LINES), work_val.get("legibility")) {
        match tooling_growth(root, &baseline, legibility, *cap) {
            Ok(Some((current, inherited, limit)))
                if current > inherited && current as f64 > limit =>
            {
                findings.push(format!(
                    "{TOOLING_LINES}: {current} tooling Python lines exceed the effective allowance {limit}; \
                     {inherited} lines inherited from the merge base, {growth} added on this branch",
                    growth = current - inherited
                ));
            }
            Ok(Some((current, inherited, limit))) => {
                tooling_note = format!(
                    ", {current} tooling Python lines within the effective allowance {limit}; \
                     {inherited} lines inherited from the merge base"
                );
            }
            Ok(None) => {}
            Err(why) => {
                return cannot_run(format!("cannot attribute tooling Python growth: {why}"));
            }
        }
    }
    for (key, limit) in &bounded {
        if key == "legibility.max_tracked_files" || exempted.contains_key(key) {
            findings.push(format!(
                "bounded capacity '{key}' conflicts with the existing ratchet policy"
            ));
        }
        match work.get(key) {
            Some(value) if *value >= 1.0 && value.fract() == 0.0 && value <= limit => {}
            Some(value) => findings.push(format!(
                "capacity '{key}' value {value} exceeds its approved integer range 1..={limit}"
            )),
            None => findings.push(format!(
                "bounded capacity '{key}' is not a ceiling in {rel}"
            )),
        }
        if old_bounded.get(key).is_some_and(|old| limit > old) {
            findings.push(format!(
                "approved capacity bound '{key}' INCREASED -- the bound itself only comes down"
            ));
        }
    }
    let mut baseline_note = String::new();
    // ADR-0030 counts generated files too. The old generated-budget number
    // measured a different set; compare the immutable baseline tree's TOTAL
    // instead. Never use the current tree or its proposed ceiling as the base.
    let total_key = "legibility.max_tracked_files";
    let total_budget = work_val
        .get("legibility")
        .and_then(|v| v.get("file_budget"))
        .and_then(toml::Value::as_table)
        .is_some();
    let (old_exempted, _) = exempt(&head_val);
    if total_budget && exempted.contains_key(total_key) {
        findings.push(format!(
            "{total_key} counts every tracked file and cannot be a generated-budget exemption"
        ));
    }
    if total_budget
        && !exempted.contains_key(total_key)
        && old_exempted
            .get(total_key)
            .is_some_and(|reason| !reason.is_empty())
        && head.contains_key(total_key)
        && head_val
            .get("legibility")
            .and_then(|v| v.get("file_budget"))
            .is_none()
    {
        let tree = match Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-tree", "-r", "-z", "--name-only", &baseline])
            .output()
        {
            Ok(out) if out.status.success() => out.stdout,
            _ => return cannot_run("cannot count tracked files in the immutable ratchet baseline"),
        };
        let count = tree.iter().filter(|&&byte| byte == 0).count();
        if count == 0 || tree.last() != Some(&0) {
            return cannot_run(
                "immutable ratchet baseline returned an empty or incomplete file list",
            );
        }
        head.insert(total_key.to_string(), count as f64);
        baseline_note = format!(", TOTAL file baseline measured from Git: {count}");
    }
    // An exemption for a key that is not a ceiling is stale bookkeeping that
    // would quietly start covering a future key of that name.
    for k in exempted.keys() {
        if !work.contains_key(k) {
            findings.push(format!(
                "[drift.generated_ceilings] '{k}' is not a ceiling in {rel} -- drop the \
                 exemption rather than leaving it to cover a future key"
            ));
        }
    }

    let mut raised = 0usize;
    for (key, w) in &work {
        let Some(h) = head.get(key) else { continue };
        if w > h {
            if exempted.contains_key(key) {
                raised += 1;
                continue;
            }
            if bounded.get(key).is_some_and(|limit| w <= limit) {
                continue;
            }
            findings.push(format!(
                "ratchet ceiling '{key}' INCREASED from {h} to {w} -- this ceiling only comes down"
            ));
        }
    }

    let ok = findings.is_empty();
    let note = if exempted.is_empty() {
        String::new()
    } else {
        format!(
            ", {} declared generated budget(s) of which {raised} rose this commit",
            exempted.len()
        )
    };
    let capacity_note = if bounded.is_empty() {
        String::new()
    } else {
        format!(", {} explicitly bounded capacity ceiling(s)", bounded.len())
    };
    report(
        ok,
        format!(
            "{} ceiling(s) checked against {}{note}{capacity_note}{baseline_note}{tooling_note}",
            work.len(),
            describe_baseline(&compared_to)
        ),
        findings,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The summary is what a reader trusts, so a self-comparison admits it there.
    #[test]
    fn a_baseline_is_described_as_what_it_is() {
        let rows: &[(&str, &str, &str, &[&str])] = &[
            (
                "no merge base",
                "HEAD",
                "HEAD (NO merge base found",
                &["task_983"],
            ),
            (
                "a commit is shortened",
                "2cd01afdcd77ff7e496c1c2878d00f0decf94961",
                "the merge base 2cd01afdcd77",
                &[],
            ),
            (
                "a short name is kept",
                "deadbeefcafe",
                "the merge base deadbeefcafe",
                &[],
            ),
            ("a shorter name is kept", "main", "the merge base main", &[]),
        ];
        let mut failed = Vec::new();
        for (name, baseline, starts, says) in rows {
            let d = describe_baseline(baseline);
            let whole = *baseline == "HEAD" || d == *starts;
            if !d.starts_with(starts) || !whole || !says.iter().all(|s| d.contains(s)) {
                failed.push(format!("{name}: want {starts:?} {says:?}, got {d:?}"));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }

    /// The ceilings read from a table, and every ratchet section naming a real one.
    #[test]
    fn a_ceiling_is_known_by_its_name_or_its_section() {
        type Row<'a> = (&'a str, &'a str, &'a [(&'a str, f64)]);
        let rows: &[Row] = &[
            (
                "a max_ prefix anywhere",
                "[anything]\nmax_unregistered = 1",
                &[("anything.max_unregistered", 1.0)],
            ),
            (
                "a stay_max_ prefix anywhere",
                "[anything]\nstay_max_x = 2",
                &[("anything.stay_max_x", 2.0)],
            ),
            (
                "a _ceiling suffix anywhere",
                "[anything]\nfoo_ceiling = 3",
                &[("anything.foo_ceiling", 3.0)],
            ),
            (
                "an inner max_ in a ratchet section",
                "[legibility]\nsoft_max_lines = 4\nenabled = 5",
                &[("legibility.soft_max_lines", 4.0)],
            ),
            (
                "an inner max_ elsewhere is not one",
                "[branding]\nsoft_max_lines = 4",
                &[],
            ),
            (
                "the build section is a ratchet section",
                "[build]\nrechunk_max_layers = 6",
                &[("build.rechunk_max_layers", 6.0)],
            ),
            (
                "nested tables keep their dotted path",
                "[a.b]\nmax_x = 3\n[a.c]\nmax_y = 4.5\nother = 9",
                &[("a.b.max_x", 3.0), ("a.c.max_y", 4.5)],
            ),
        ];
        let mut failed = Vec::new();
        for (name, text, want) in rows {
            let mut got = BTreeMap::new();
            ceilings(&text.parse().unwrap(), "", &mut got);
            if !got
                .iter()
                .map(|(k, v)| (k.as_str(), *v))
                .eq(want.iter().copied())
            {
                failed.push(format!("{name}: want {want:?}, got {got:?}"));
            }
        }
        let ssot = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join(SSOT);
        let ssot: toml::Value = std::fs::read_to_string(ssot).unwrap().parse().unwrap();
        for section in RATCHET_SECTIONS {
            if section.contains('.') || ssot.get(section).is_none() {
                failed.push(format!(
                    "{section}: not a top-level table of {SSOT}, so it can never match"
                ));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
