// AI-hint: Size and shape ratchets from [legibility], AI-hint headers that swallowed a shebang or build directive, and the legacy archive comparison.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-gen/src/main.rs, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{at, repr, ssot, strings, tracked, Check, Ctx, SSOT};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("legibility-ratchet", legibility_ratchet),
    ("legacy-archive", legacy_archive),
    ("header-integrity", |ctx| {
        header_integrity(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("ratchet-ceilings-present", |ctx| {
        ssot(&ctx.root)
            .and_then(|ssot| missing_ceilings(&ssot))
            .unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

/// Python's `repr` of a key that may be absent.
fn shown(value: Option<&Value>) -> String {
    value.map_or("None".to_owned(), repr)
}

/// `value` as an integer no smaller than `least`; wide, so no ceiling arithmetic can overflow.
fn int(value: Option<&Value>, least: i64) -> Option<i128> {
    let n = value.and_then(Value::as_integer)?;
    (n >= least).then_some(n.into())
}

/// MiB of the committed blobs: a checkout's line-ending expansion is not part of the tree.
fn tracked_mib(root: &Path) -> Result<i128, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--format=%(stage) %(objectsize) %(path)"])
        .output()
        .map_err(|e| format!("git could not be run in {}: {e}", root.display()))?;
    if !out.status.success() {
        return Err(format!(
            "git cannot size the index of {}: {}",
            root.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let (mut bytes, mut unmerged) = (0u64, BTreeSet::new());
    let listing = String::from_utf8_lossy(&out.stdout);
    for entry in listing.split_terminator('\0') {
        let mut fields = entry.splitn(3, ' ');
        if fields.next() != Some("0") {
            unmerged.extend(fields.nth(1));
        } else if let Some(size) = fields.next().filter(|size| *size != "-") {
            // "-" is a submodule commit, which has no size.
            bytes += size
                .parse::<u64>()
                .map_err(|e| format!("git gave size {size:?}: {e}"))?;
        }
    }
    if let Some(first) = unmerged.first() {
        return Err(format!(
            "{} unmerged path(s) (first: {first}) -- a mid-merge index has no single size; resolve the merge, then measure",
            unmerged.len()
        ));
    }
    Ok((bytes as f64 / 1_048_576.0).round_ties_even() as i128)
}

/// Lines of a hand-written file; 0 for a rendered one, and for a path with no file behind it.
fn hand_written_lines(path: &Path) -> Result<i128, String> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::IsADirectory
            ) =>
        {
            return Ok(0)
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let text = String::from_utf8_lossy(&data).replace("\r\n", "\n");
    let head = text.chars().take(600).collect::<String>().to_uppercase();
    if head.contains("GENERATED") && head.contains("DO NOT EDIT") {
        return Ok(0);
    }
    Ok(data.iter().filter(|b| **b == b'\n').count() as i128)
}

/// `fnmatchcase`, in which a star crosses `/` and a run of stars is one star.
fn matcher(pattern: &str) -> Result<glob::Pattern, String> {
    let mut plain = pattern.to_owned();
    while plain.contains("**") {
        plain = plain.replace("**", "*");
    }
    glob::Pattern::new(&plain)
        .map_err(|e| format!("[legibility.file_budget] glob {pattern:?}: {e}"))
}

fn over(name: &str, got: i128, cap: i128, allow: i128) -> Option<String> {
    let headroom = if allow == 0 {
        String::new()
    } else {
        format!(" (+{allow} headroom)")
    };
    (got > cap + allow).then(|| {
        format!("{name} = {got}, over the floor of {cap}{headroom}. This ratchet only comes DOWN: fold or delete, do not raise it.")
    })
}

/// Charges each file to the first domain, in `order`, whose glob matches it. Returns the
/// per-domain table, empty when there is no budget to compare with.
fn file_budget(
    budget: Option<&Value>,
    files: &[String],
    headroom: i128,
    viol: &mut Vec<String>,
) -> Result<String, String> {
    let Some(budget) = budget.filter(|b| b.as_table().is_some_and(|t| !t.is_empty())) else {
        viol.push("[legibility.file_budget] is absent -- ADR-0030's 500-file budget is then bounded by nothing".into());
        return Ok(String::new());
    };
    for key in ["target_tracked_files", "target_bootstrap_files"] {
        let v = budget.get(key);
        if int(v, 1).is_none() {
            viol.push(format!(
                "[legibility.file_budget].{key} must be a positive integer (got {})",
                shown(v)
            ));
        }
    }
    let listed = budget.get("order").and_then(Value::as_array);
    let named: Option<Vec<&str>> =
        listed.and_then(|names| names.iter().map(Value::as_str).collect());
    let domains = budget.get("domains").and_then(Value::as_table);
    if named.as_ref().is_none_or(Vec::is_empty) || domains.is_none_or(toml::Table::is_empty) {
        viol.push("[legibility.file_budget] needs a non-empty order list and domains table".into());
    }
    let mut order: Vec<&str> = Vec::new();
    for name in named.unwrap_or_default() {
        if !order.contains(&name) {
            order.push(name);
        }
    }
    let spec = |domain: &str, key: &str| domains.and_then(|d| d.get(domain)?.get(key));

    let mut globs = Vec::new();
    for d in &order {
        for key in ["max_files", "target_files"] {
            let v = spec(d, key);
            if int(v, 0).is_none() {
                viol.push(format!("[legibility.file_budget.domains.{d}].{key} must be a non-negative integer (got {})", shown(v)));
            }
        }
        let list = spec(d, "globs").and_then(Value::as_array);
        let list = list.map_or(&[][..], Vec::as_slice);
        let texts: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
        if list.is_empty() || texts.len() < list.len() || texts.contains(&"") {
            viol.push(format!(
                "[legibility.file_budget.domains.{d}].globs must be a non-empty list of strings"
            ));
        }
        let patterns: Result<Vec<_>, _> = texts.into_iter().map(matcher).collect();
        globs.push(patterns?);
    }
    let declared = domains.into_iter().flat_map(toml::Table::keys);
    let missing: Vec<&str> = order
        .iter()
        .copied()
        .filter(|d| domains.is_none_or(|all| !all.contains_key(*d)))
        .chain(declared.map(String::as_str).filter(|d| !order.contains(d)))
        .collect();
    if !missing.is_empty() {
        viol.push(format!(
            "[legibility.file_budget] order and domains disagree on: {}",
            missing.join(", ")
        ));
    }

    let mut counts = vec![0; order.len()];
    let mut homeless = Vec::new();
    for rel in files {
        match globs.iter().position(|g| g.iter().any(|p| p.matches(rel))) {
            Some(home) => counts[home] += 1,
            None => homeless.push(rel),
        }
    }
    if let Some(first) = homeless.first() {
        viol.push(format!(
            "{} tracked file(s) belong to no [legibility.file_budget] domain (first: {first})",
            homeless.len()
        ));
    }
    let (mut planned, mut table) = (0, Vec::new());
    for (d, n) in order.iter().zip(counts) {
        let (cap, goal) = (spec(d, "max_files"), spec(d, "target_files"));
        if let Some(cap) = int(cap, i64::MIN) {
            viol.extend(over(&format!("files.{d}"), n, cap, headroom));
        }
        planned += int(goal, i64::MIN).unwrap_or(0);
        table.push(format!("files.{d}={n}/{}(->{})", shown(cap), shown(goal)));
    }
    let target = budget.get("target_tracked_files");
    if let Some(target) = int(target, i64::MIN).filter(|t| planned > *t) {
        viol.push(format!("[legibility.file_budget] domain targets sum to {planned}, over target_tracked_files = {target}"));
    }
    if table.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "[legibility] files toward target {}: {}",
        target.map_or("-".to_owned(), repr),
        table.join("  ")
    ))
}

fn legibility_ratchet(ctx: &Ctx) -> Check {
    let bootstrap = std::env::var_os("MIOS_BOOTSTRAP_ROOT")
        .filter(|v| !v.is_empty())
        .map_or_else(|| ctx.root.join("..").join("mios-bootstrap"), PathBuf::from);
    legibility(&ctx.root, &bootstrap).unwrap_or_else(Check::cannot_run)
}

fn legibility(root: &Path, bootstrap: &Path) -> Result<Check, String> {
    let ssot = ssot(root)?;
    let limit = |key: &str| at(&ssot, "legibility").and_then(|l| l.get(key));
    if int(limit("max_automation_phases"), 0).is_none() {
        let why = "mios.toml [legibility].max_automation_phases must be a nonnegative integer";
        return Ok(Check::of(vec![why.into()], ""));
    }
    if !root.join(".git").exists() {
        return Ok(Check::pass(
            "skipped: no tracked file was listed, so no ratchet was measured",
        ));
    }
    let files = tracked(root, &[])?;
    let mib = tracked_mib(root)?;

    let is_test = |rel: &str| {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        name.starts_with("test-") || name.starts_with("test_")
    };
    let ai_plane = strings(&ssot, "legibility.python_ai_plane_prefixes");
    let (mut shell, mut powershell, mut python) = (0, 0, 0);
    let (mut phases, mut verbs) = (0, 0);
    let (mut top_level, mut dirs) = (BTreeSet::new(), BTreeSet::new());
    for rel in &files {
        let kind = if rel.ends_with(".sh") || rel.ends_with(".bash") {
            Some(&mut shell)
        } else if rel.ends_with(".ps1") || rel.ends_with(".psm1") {
            Some(&mut powershell)
        } else if rel.ends_with(".py")
            && !is_test(rel)
            && !ai_plane.iter().any(|p| rel.starts_with(p.as_str()))
        {
            Some(&mut python)
        } else {
            None
        };
        if let Some(lines) = kind {
            *lines += hand_written_lines(&root.join(rel))?;
        }
        let numbered = |name: &str| name.chars().take(2).all(|c| c.is_ascii_digit());
        phases += i128::from(
            rel.ends_with(".sh") && rel.strip_prefix("automation/").is_some_and(numbered),
        );
        verbs += i128::from(
            rel.strip_prefix("usr/libexec/mios/")
                .is_some_and(|name| !name.contains('/'))
                && !is_test(rel),
        );
        top_level.insert(rel.split('/').next());
        dirs.extend(rel.match_indices('/').map(|(end, _)| &rel[..end]));
    }

    let mut viol = Vec::new();
    let mut sister = None;
    if bootstrap.is_dir() && bootstrap.join(".git").exists() {
        match tracked(bootstrap, &[]) {
            Ok(files) => sister = Some(files.len() as i128),
            Err(why) => viol.push(why),
        }
    }
    if sister.is_none() {
        viol.push(format!("mios-bootstrap is not a checkout at {} (set MIOS_BOOTSTRAP_ROOT): its file budget cannot be measured", bootstrap.display()));
    }
    let depth = dirs.iter().map(|d| d.matches('/').count() + 1).max();
    // By ceiling name without its "max_".
    let measured = BTreeMap::from([
        ("automation_phases", Some(phases)),
        ("bootstrap_files", sister),
        ("directories", Some(dirs.len() as i128)),
        ("libexec_verbs", Some(verbs)),
        ("ps_lines", Some(powershell)),
        ("shell_lines", Some(shell)),
        ("tooling_python_lines", Some(python)),
        ("top_level_entries", Some(top_level.len() as i128)),
        ("tracked_files", Some(files.len() as i128)),
        ("tracked_mb", Some(mib)),
        ("tree_depth", Some(depth.unwrap_or(0) as i128)),
    ]);

    let mut headroom = |key: &str| match limit(key) {
        None => 0,
        v => int(v, 0).unwrap_or_else(|| {
            viol.push(format!(
                "[legibility].{key} must be a non-negative integer (got {})",
                shown(v)
            ));
            0
        }),
    };
    let more_files = headroom("ratchet_headroom_files");
    let more_lines_pct = headroom("ratchet_headroom_lines_pct");
    let domains = file_budget(limit("file_budget"), &files, more_files, &mut viol)?;

    let mut table = Vec::new();
    for (name, got) in measured {
        let cap = limit(&format!("max_{name}"));
        if cap.is_none() {
            viol.push(format!(
                "[legibility].max_{name} is absent -- no ceiling is configured"
            ));
        }
        let Some(got) = got else { continue };
        table.push(format!("{name}={got}/{}", cap.map_or("-".to_owned(), repr)));
        let label = name.replace("top_level_entries", "top-level entries");
        viol.extend(match cap {
            None => None,
            Some(Value::Integer(cap)) => {
                let cap = i128::from(*cap);
                let allow = if name.ends_with("_lines") {
                    (cap * more_lines_pct).div_euclid(100)
                } else if name == "libexec_verbs" {
                    more_files
                } else {
                    0
                };
                over(&label, got, cap, allow)
            }
            Some(Value::Float(cap)) => over(&label, got, cap.floor() as i128, 0),
            Some(cap) => Some(format!(
                "[legibility].max_{name} must be a number (got {})",
                repr(cap)
            )),
        });
    }
    let mut report = vec![
        format!("[legibility] {}", table.join("  ")),
        format!("[legibility] headroom files=+{more_files} lines=+{more_lines_pct}%"),
    ];
    if !domains.is_empty() {
        report.push(domains);
    }
    if viol.is_empty() {
        return Ok(Check::pass(report.join("\n")));
    }
    // A failing run prints only its findings, and the measurements are read from both.
    viol.extend(report);
    Ok(Check::of(viol, ""))
}

fn legacy_archive(ctx: &Ctx) -> Check {
    let root = &ctx.root;
    if std::env::var_os("CTX").is_some_and(|v| !v.is_empty()) || root == Path::new("/tmp/build") {
        return Check::pass("legacy archive: SKIPPED in-image OCI build (the drift-gate job enforces it on full history)");
    }
    let catalog = std::env::var_os("MIOS_NATIVE_BIN_DIR").filter(|v| !v.is_empty());
    compare_archive(root, catalog.map(PathBuf::from).as_deref())
}

/// The outcome of `mios-gen archive --check`, which owns the comparison.
fn compare_archive(root: &Path, catalog: Option<&Path>) -> Check {
    let gen = if let Some(catalog) = catalog {
        let gen = catalog.join("mios-gen");
        if !std::fs::metadata(&gen)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            return Check::cannot_run(format!(
                "configured mios-gen is missing or not executable: {}",
                gen.display()
            ));
        }
        gen
    } else {
        let candidates = [
            root.join("tools/native/target/release/mios-gen"),
            root.join("tools/native/target/debug/mios-gen"),
            "/usr/libexec/mios/mios-gen".into(),
            "/usr/bin/mios-gen".into(),
        ];
        let Some(gen) = candidates.into_iter().find(|c| c.is_file()) else {
            return Check::cannot_run("mios-gen is not built, so the legacy archive was never compared -- build it: cd tools/native && cargo build -p mios-gen");
        };
        gen
    };
    let run = Command::new(&gen)
        .args(["archive", "--check", "--root"])
        .arg(root)
        .output();
    let run = match run {
        Ok(run) => run,
        Err(e) => {
            return Check::cannot_run(format!(
                "{} archive --check could not run: {e}",
                gen.display()
            ))
        }
    };
    let streams = [&run.stdout, &run.stderr].map(|s| String::from_utf8_lossy(s).trim().to_owned());
    let said = streams.join("\n").trim().to_owned();
    let code = run.status.code();
    if said.is_empty() {
        let code = code.unwrap_or_else(|| -run.status.signal().unwrap_or(0));
        return Check::cannot_run(format!(
            "{} archive --check exited {code} with no output",
            gen.display()
        ));
    }
    match code {
        Some(0) => Check::pass(said),
        Some(2) => Check::cannot_run(said),
        _ => Check::of(said.lines().map(str::to_owned).collect(), ""),
    }
}

/// The line boundaries of Python's `str.splitlines`, once `\r\n` is one of them.
const LINE_ENDS: [char; 10] = [
    '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];

fn header_integrity(root: &Path) -> Result<Check, String> {
    let files = tracked(root, &[]).map_err(|why| {
        format!("cannot enumerate the tree ({why}), so no file header was inspected")
    })?;
    let rx = |pattern| Regex::new(pattern).map_err(|e| e.to_string());
    // Python's `\s` also holds the unit separator.
    let shebang = rx(r"AI-hint:[\s\x1f]*!")?;
    let directive = rx(r"AI-hint:[\s\x1f]*(?:bash|sh|python3?|pwsh|zsh)?[\s\x1f]*MIOS_[A-Z_]+=")?;
    let mut viol = Vec::new();
    let (mut inspected, mut absent) = (0, 0);
    for rel in &files {
        let path = root.join(rel);
        if !path.is_file() {
            absent += 1;
            continue;
        }
        let mut raw = Vec::new();
        std::fs::File::open(&path)
            .and_then(|f| f.take(4096).read_to_end(&mut raw))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let Ok(head) = String::from_utf8(raw) else {
            continue;
        };
        if head.contains('\0') {
            continue;
        }
        inspected += 1;
        for line in head.replace("\r\n", "\n").split(LINE_ENDS).take(5) {
            let why = if shebang.is_match(line) {
                "the shebang was absorbed into the AI-hint -- the file has no interpreter line any more"
            } else if directive.is_match(line) {
                "a MIOS_* build directive was folded into the AI-hint instead of standing on its own line"
            } else {
                continue;
            };
            viol.push(format!("{rel}: {why}"));
            break;
        }
    }
    if !viol.is_empty() {
        viol.push("A header tagger must never consume line 1. Restore the shebang and the directive, then re-tag.".into());
    } else if inspected == 0 {
        return Err(format!("git listed {} tracked file(s) but not one could be read ({absent} missing from the worktree), so no file header was inspected", files.len()));
    }
    Ok(Check::of(
        viol,
        format!("{inspected} file header(s) inspected for an absorbed shebang or directive"),
    ))
}

/// Every shrink-only ceiling the gates read. An absent one leaves its gate nothing to compare
/// against, which looks like a pass.
const CEILINGS: &[(&str, &[&str])] = &[
    (
        "legibility",
        &[
            "max_tracked_files",
            "max_tracked_mb",
            "max_shell_lines",
            "max_ps_lines",
            "max_tooling_python_lines",
            "max_libexec_verbs",
            "max_top_level_entries",
            "max_directories",
            "max_tree_depth",
            "max_automation_phases",
            "max_bootstrap_files",
        ],
    ),
    (
        "docs",
        &[
            "max_unmigrated_narrative",
            "max_overlong_hints",
            "max_stale_refs",
            "max_undocumented_components",
            "max_stub_verb_pages",
            "max_retired_code_exemptions",
        ],
    ),
    ("docs.harvest", &["max_files", "max_words"]),
    ("resolver", &["max_key_divergence", "max_value_divergence"]),
    ("testing.negative_coverage_exempt", &["max_exempt"]),
    ("langx", &["libexec_bash_ceiling"]),
    (
        "ci",
        &[
            "max_unclaimed_suites",
            "max_tool_skips",
            "max_exempt_suites",
        ],
    ),
    (
        "tests",
        &[
            "max_leaked_fixtures",
            "max_failure_path_leaks",
            "max_checks_without_negative",
        ],
    ),
];

fn missing_ceilings(ssot: &Value) -> Result<Check, String> {
    let mut names: Vec<String> = CEILINGS
        .iter()
        .flat_map(|(table, keys)| keys.iter().map(move |key| format!("{table}.{key}")))
        .collect();
    for table in ["testing.rust_coverage", "testing.rust_coverage.crates"] {
        if at(ssot, table).is_some_and(|t| !t.is_table()) {
            return Err(format!("{SSOT} [{table}] is not a table"));
        }
    }
    let crates = at(ssot, "testing.rust_coverage.crates").and_then(Value::as_table);
    let mut crates: Vec<_> = crates.into_iter().flatten().collect();
    crates.sort_by_key(|(name, _)| *name);
    let set = |v: Option<&Value>| match v {
        Some(Value::Integer(n)) => *n >= 0,
        // Python's `v < 0` is false for nan.
        Some(Value::Float(f)) => f.is_nan() || *f >= 0.0,
        _ => false,
    };
    names.retain(|name| !set(at(ssot, name)));
    // A crate name may hold a dot, so its floor is not looked up by path.
    names.extend(
        crates
            .into_iter()
            .filter(|(_, spec)| !set(spec.get("floor")))
            .map(|(name, _)| format!("testing.rust_coverage.crates.{name}.floor")),
    );
    let found = names.iter().filter_map(|name| name.rsplit_once('.'));
    let found = found.map(|(table, key)| format!("[{table}].{key} is absent or not a nonnegative number -- the ratchet has no ceiling to compare against"));
    Ok(Check::of(found.collect(), "every ratchet ceiling is set"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn repo(root: &Path, files: &[(&str, &str)]) {
        for (rel, text) in files {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        for args in [&["init", "-q"][..], &["add", "-A"]] {
            let git = Command::new("git").arg("-C").arg(root).args(args).status();
            assert!(git.unwrap().success());
        }
    }

    const LIMITS: &str = r#"
[legibility]
max_automation_phases = 1
max_bootstrap_files = 1
max_directories = 5
max_libexec_verbs = 0
max_ps_lines = 0
max_shell_lines = 100
max_tooling_python_lines = 1
max_top_level_entries = 3
max_tracked_files = 5
max_tracked_mb = 0
max_tree_depth = 3
ratchet_headroom_files = 1
ratchet_headroom_lines_pct = 1
[legibility.file_budget]
target_tracked_files = 5
target_bootstrap_files = 5
order = ["ssot", "misc"]
[legibility.file_budget.domains.ssot]
max_files = 0
target_files = 1
globs = ["usr/share/**"]
[legibility.file_budget.domains.misc]
max_files = 4
target_files = 4
globs = ["*"]
"#;

    /// The ratchet over LIMITS edited by `swap`, with `shell` lines in the one phase.
    fn ratchet(swap: (&str, &str), shell: usize) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        let (root, bootstrap) = (tmp.path().join("mios"), tmp.path().join("boot"));
        repo(&bootstrap, &[("a", "")]);
        repo(
            &root,
            &[
                (SSOT, &LIMITS.replace(swap.0, swap.1)),
                ("automation/01-a.sh", &"#\n".repeat(shell)),
                ("automation/lib.sh", "# Generated; do not edit\n#\n"),
                ("tools/a.py", "x = 1\n"),
                ("tools/test-a.py", "x = 1\nx = 2\n"),
            ],
        );
        legibility(&root, &bootstrap).unwrap()
    }

    #[test]
    fn a_tree_within_its_ceilings_and_headroom_reports_its_measurements() {
        let clean = ratchet(("", ""), 101);
        assert_eq!(clean.findings, Vec::<String>::new());
        assert_eq!(
            clean.summary,
            "[legibility] automation_phases=1/1  bootstrap_files=1/1  directories=5/5  libexec_verbs=0/0  ps_lines=0/0  shell_lines=101/100  tooling_python_lines=1/1  top_level_entries=3/3  tracked_files=5/5  tracked_mb=0/0  tree_depth=3/3\n\
             [legibility] headroom files=+1 lines=+1%\n\
             [legibility] files toward target 5: files.ssot=1/0(->1)  files.misc=4/4(->4)"
        );
    }

    #[test]
    fn the_ai_plane_is_not_tooling() {
        let ceiling = "max_tooling_python_lines = 1";
        for (prefix, findings) in [("tools/", 0), ("usr/", 4)] {
            let exempt =
                format!("max_tooling_python_lines = 0\npython_ai_plane_prefixes = [\"{prefix}\"]");
            assert_eq!(ratchet((ceiling, &exempt), 1).findings.len(), findings);
        }
    }

    #[test]
    fn each_overrun_or_malformed_limit_is_named_before_the_measurements() {
        for (swap, shell, expected) in [
            (("", ""), 102, "shell_lines = 102, over the floor of 100 (+1 headroom). This ratchet only comes DOWN: fold or delete, do not raise it."),
            (("max_files = 4", "max_files = 2"), 1, "files.misc = 4, over the floor of 2 (+1 headroom). This ratchet only comes DOWN: fold or delete, do not raise it."),
            (("entries = 3", "entries = 2"), 1, "top-level entries = 3, over the floor of 2. This ratchet only comes DOWN: fold or delete, do not raise it."),
            (("max_tracked_files = 5", "max_tracked_files = 4"), 1, "tracked_files = 5, over the floor of 4. This ratchet only comes DOWN: fold or delete, do not raise it."),
            (("max_bootstrap_files = 1", "max_bootstrap_files = 0"), 1, "bootstrap_files = 1, over the floor of 0. This ratchet only comes DOWN: fold or delete, do not raise it."),
            (("max_ps_lines = 0\n", ""), 1, "[legibility].max_ps_lines is absent -- no ceiling is configured"),
            (("lines_pct = 1", "lines_pct = \"1\""), 1, "[legibility].ratchet_headroom_lines_pct must be a non-negative integer (got '1')"),
            (("target_bootstrap_files = 5\n", ""), 1, "[legibility.file_budget].target_bootstrap_files must be a positive integer (got None)"),
            (("target_tracked_files = 5", "target_tracked_files = 4"), 1, "[legibility.file_budget] domain targets sum to 5, over target_tracked_files = 4"),
            (("[\"*\"]", "[\"tools/*\"]"), 1, "2 tracked file(s) belong to no [legibility.file_budget] domain (first: automation/01-a.sh)"),
            (("[\"ssot\", \"misc\"]", "[\"misc\"]"), 1, "[legibility.file_budget] order and domains disagree on: ssot"),
        ] {
            let found = ratchet(swap, shell).findings;
            assert_eq!(found.first().map(String::as_str), Some(expected));
            assert!(found[1].starts_with("[legibility] ") || swap.0.starts_with("[\"ssot"), "{found:?}");
        }
    }

    #[test]
    fn a_missing_sister_checkout_and_a_mid_merge_index_are_not_clean() {
        let tmp = tempfile::tempdir().unwrap();
        repo(tmp.path(), &[(SSOT, LIMITS), ("a", "")]);
        let found = legibility(tmp.path(), Path::new("/nonexistent")).unwrap();
        assert_eq!(found.findings[0], "mios-bootstrap is not a checkout at /nonexistent (set MIOS_BOOTSTRAP_ROOT): its file budget cannot be measured");

        let info = tmp.path().join("info");
        let oid = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
        std::fs::write(
            &info,
            format!("0 {oid}\ta\n100644 {oid} 1\ta\n100644 {oid} 2\ta\n"),
        )
        .unwrap();
        let git = Command::new("git")
            .arg("-C")
            .arg(tmp.path())
            .args(["update-index", "--index-info"])
            .stdin(std::fs::File::open(info).unwrap())
            .status();
        assert!(git.unwrap().success());
        let why = legibility(tmp.path(), tmp.path()).unwrap_err();
        assert_eq!(why, "1 unmerged path(s) (first: a) -- a mid-merge index has no single size; resolve the merge, then measure");
    }

    #[test]
    fn an_absorbed_shebang_or_directive_is_named_and_an_unread_tree_is_not_clean() {
        let tmp = tempfile::tempdir().unwrap();
        let fine = "#!/bin/sh\n# AI-hint: Runs.\n# MIOS_A=1\n";
        repo(tmp.path(), &[("fine.sh", fine)]);
        let clean = header_integrity(tmp.path()).unwrap();
        assert!(clean.findings.is_empty());
        assert_eq!(
            clean.summary,
            "1 file header(s) inspected for an absorbed shebang or directive"
        );

        repo(
            tmp.path(),
            &[
                ("a.sh", "# AI-hint: !/usr/bin/env bash A probe.\n"),
                (
                    "b.sh",
                    "#!/bin/sh\r\n# AI-hint: bash MIOS_APPLY=1 A probe.\r\n",
                ),
            ],
        );
        assert_eq!(header_integrity(tmp.path()).unwrap().findings, [
            "a.sh: the shebang was absorbed into the AI-hint -- the file has no interpreter line any more",
            "b.sh: a MIOS_* build directive was folded into the AI-hint instead of standing on its own line",
            "A header tagger must never consume line 1. Restore the shebang and the directive, then re-tag.",
        ]);

        for name in ["a.sh", "b.sh", "fine.sh"] {
            std::fs::remove_file(tmp.path().join(name)).unwrap();
        }
        assert_eq!(header_integrity(tmp.path()).unwrap_err(), "git listed 3 tracked file(s) but not one could be read (3 missing from the worktree), so no file header was inspected");
    }

    #[test]
    fn each_unset_ceiling_is_named() {
        let found = |edit: &dyn Fn(String) -> String| {
            let mut text = String::new();
            for (table, keys) in CEILINGS {
                text += &format!("[{table}]\n");
                keys.iter().for_each(|key| text += &format!("{key} = 0\n"));
            }
            text += "[testing.rust_coverage.crates.\"a.b\"]\nfloor = 1.5\n";
            let ssot = edit(text).parse::<toml::Table>().unwrap().into();
            missing_ceilings(&ssot).map(|c| c.findings)
        };
        assert_eq!(found(&|t| t).unwrap(), Vec::<String>::new());
        assert_eq!(found(&|_| String::new()).unwrap().len(), 29);
        for (from, to, name) in [
            ("max_words = 0", "", "[docs.harvest].max_words"),
            (
                "max_words = 0",
                "max_words = -1",
                "[docs.harvest].max_words",
            ),
            (
                "max_words = 0",
                "max_words = true",
                "[docs.harvest].max_words",
            ),
            (
                "floor = 1.5",
                "",
                "[testing.rust_coverage.crates.a.b].floor",
            ),
        ] {
            assert_eq!(found(&|t| t.replace(from, to)).unwrap(), [format!("{name} is absent or not a nonnegative number -- the ratchet has no ceiling to compare against")]);
        }
        assert!(found(&|_| "testing.rust_coverage = 1".into()).is_err());
    }

    #[test]
    fn the_archive_verdict_is_the_comparing_programs() {
        let tmp = tempfile::tempdir().unwrap();
        let gen = tmp.path().join("mios-gen");
        let run = |script: &str| {
            std::fs::write(&gen, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&gen, PermissionsExt::from_mode(0o755)).unwrap();
            // Another test's fork can briefly hold the just-written script open.
            loop {
                let check = compare_archive(tmp.path(), Some(tmp.path()));
                match &check.cannot_run {
                    Some(why) if why.contains("Text file busy") => continue,
                    _ => return check,
                }
            }
        };
        let clean = run("[ \"$1 $2 $3\" = 'archive --check --root' ] && echo holds");
        assert!(clean.findings.is_empty() && clean.cannot_run.is_none());
        assert_eq!(clean.summary, "holds");
        assert_eq!(
            run("echo 'extra: x'; echo why >&2; exit 1").findings,
            ["extra: x", "why"]
        );
        assert_eq!(run("echo shallow; exit 2").cannot_run.unwrap(), "shallow");
        assert!(run("exit 0")
            .cannot_run
            .unwrap()
            .ends_with("archive --check exited 0 with no output"));
        std::fs::remove_file(&gen).unwrap();
        let gone = compare_archive(tmp.path(), Some(tmp.path()))
            .cannot_run
            .unwrap();
        assert!(gone.starts_with("configured mios-gen is missing or not executable: "));
    }
}
