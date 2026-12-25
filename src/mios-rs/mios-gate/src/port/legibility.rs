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
    let catalog = std::env::var_os("MIOS_NATIVE_BIN_DIR").filter(|v| !v.is_empty());
    compare_archive(&ctx.root, catalog.map(PathBuf::from).as_deref())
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
        // Nothing exceeds nan or infinity.
        Some(Value::Float(f)) => f.is_finite() && *f >= 0.0,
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
    use crate::doc_refs::fixture::{agree, every, plant, row, said, Pairs};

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
    const SHELL: &str = "automation/01-a.sh";

    #[test]
    fn size_and_shape() {
        let sister = tempfile::tempdir().unwrap();
        plant(sister.path(), [("a", "")]);
        let long = |lines: usize| "#\n".repeat(lines);
        let (within, past) = (long(101), long(102));
        let of = |check: &str, name: &str, edit: Pairs, files: Pairs, want: &str| {
            let down = ". This ratchet only comes DOWN: fold or delete, do not raise it.";
            row(name, check, edit, files, &want.replace(" DOWN", down))
        };
        let row = |name: &str, edit: Pairs, files: Pairs, want: &str| {
            of("findings", name, edit, files, want)
        };
        let clean = "clean: [legibility] automation_phases=1/1...";
        let measured = |shell: usize, misc: usize, headroom: usize| {
            format!(
                "[legibility] automation_phases=1/1  bootstrap_files=1/1  directories=5/5  libexec_verbs=0/0  ps_lines=0/0  shell_lines={shell}/100  tooling_python_lines=1/1  top_level_entries=3/3  tracked_files=5/5  tracked_mb=0/0  tree_depth=3/3\n\
                 [legibility] headroom files=+1 lines=+{headroom}%\n\
                 [legibility] files toward target 5: files.ssot=1/0(->1)  files.misc=4/{misc}(->4)"
            )
        };
        let budget = LIMITS.find("[legibility.file_budget]").unwrap();
        let integer = |key: &str, got: &str| {
            format!("[legibility.file_budget].{key} must be a positive integer (got {got})")
        };
        let domain = |key: &str, got: &str| {
            format!("[legibility.file_budget.domains.misc].{key} must be a non-negative integer (got {got})")
        };
        let headroom = |key: &str, got: &str| {
            format!("[legibility].{key} must be a non-negative integer (got {got})")
        };
        let (globs, phases) = (
            "[legibility.file_budget.domains.misc].globs must be a non-empty list of strings",
            "mios.toml [legibility].max_automation_phases must be a nonnegative integer",
        );
        let homeless = "tracked file(s) belong to no [legibility.file_budget] domain";
        let mut rows = vec![
            of("whole", "a tree within its ceilings and headroom", &[], &[(SHELL, &within)], &format!("clean: {}", measured(101, 4, 1))),
            of("whole", "findings come before the measurements", &[], &[(SHELL, &past)], &format!("shell_lines = 102, over the floor of 100 (+1 headroom) DOWN\n{}", measured(102, 4, 1))),
            of("whole", "headroom left out counts as none", &[("ratchet_headroom_lines_pct = 1\n", "")], &[], &format!("clean: {}", measured(1, 4, 0))),
            row("line headroom is a share of the ceiling", &[("lines_pct = 1", "lines_pct = 2")], &[(SHELL, &past)], clean),
            row("no line headroom", &[("ratchet_headroom_lines_pct = 1\n", "")], &[(SHELL, &within)], "shell_lines = 101, over the floor of 100 DOWN"),
            row("a domain past its headroom", &[("max_files = 4", "max_files = 2")], &[], "files.misc = 4, over the floor of 2 (+1 headroom) DOWN"),
            row("no file headroom", &[("ratchet_headroom_files = 1\n", "")], &[], "files.ssot = 1, over the floor of 0 DOWN"),
            row(
                "headroom stops short of the exact ceilings",
                &[("headroom_files = 1", "headroom_files = 5"), ("lines_pct = 1", "lines_pct = 50"), ("max_bootstrap_files = 1", "max_bootstrap_files = 0"), ("max_automation_phases = 1", "max_automation_phases = 0"), ("entries = 3", "entries = 2"), ("max_tracked_files = 5", "max_tracked_files = 4")],
                &[],
                "automation_phases = 1, over the floor of 0 DOWN\nbootstrap_files = 1, over the floor of 0 DOWN\ntop-level entries = 3, over the floor of 2 DOWN\ntracked_files = 5, over the floor of 4 DOWN",
            ),
            row("a deeper tree", &[], &[("a/b/c/d/e/f", "x\n")], "directories = 10, over the floor of 5 DOWN\ntop-level entries = 4, over the floor of 3 DOWN\ntracked_files = 6, over the floor of 5 DOWN\ntree_depth = 5, over the floor of 3 DOWN"),
            row("more directories", &[("max_tracked_files = 5", "max_tracked_files = 6")], &[("tools/y/x", "x\n")], "directories = 6, over the floor of 5 DOWN"),
            row("more at the top", &[("max_tracked_files = 5", "max_tracked_files = 6")], &[("f", "x\n")], "top-level entries = 4, over the floor of 3 DOWN"),
            row(
                "verbs, without their tests or anything below them",
                &[("max_directories = 5", "max_directories = 8"), ("max_tree_depth = 3", "max_tree_depth = 4"), ("max_tracked_files = 5", "max_tracked_files = 10"), ("max_files = 4", "max_files = 9")],
                &[("usr/libexec/mios/v", ""), ("usr/libexec/mios/w", ""), ("usr/libexec/mios/test-v", ""), ("usr/libexec/mios/test_w", ""), ("usr/libexec/mios/sub/x", "")],
                "libexec_verbs = 2, over the floor of 0 (+1 headroom) DOWN",
            ),
            row(
                "hand-written PowerShell, bash and Python",
                &[("max_tracked_files = 5", "max_tracked_files = 10"), ("max_files = 4", "max_files = 9"), ("max_shell_lines = 100", "max_shell_lines = 1")],
                &[("tools/a.ps1", "x\r\nx\r\n"), ("tools/b.psm1", "x\n"), ("tools/c.ps1", "# GENERATED -- do not edit\r\nx\r\n"), ("tools/d.bash", "x\n"), ("tools/e.py", "x\n")],
                "ps_lines = 3, over the floor of 0 DOWN\nshell_lines = 2, over the floor of 1 DOWN\ntooling_python_lines = 2, over the floor of 1 DOWN",
            ),
            row("Python of the AI plane", &[("python_lines = 1", "python_lines = 0\npython_ai_plane_prefixes = [\"tools/\"]")], &[], clean),
            row("Python outside the AI plane", &[("python_lines = 1", "python_lines = 0\npython_ai_plane_prefixes = [\"usr/\"]")], &[], "tooling_python_lines = 1, over the floor of 0 DOWN"),
            row("a ceiling with a fraction", &[("max_tracked_mb = 0", "max_tracked_mb = 0.5")], &[], clean),
            row("a ceiling in quotes", &[("max_ps_lines = 0", "max_ps_lines = \"0\"")], &[], "[legibility].max_ps_lines must be a number (got '0')"),
            row("no phase ceiling", &[("max_automation_phases = 1\n", "")], &[], phases),
            row("a negative phase ceiling", &[("max_automation_phases = 1", "max_automation_phases = -1")], &[], phases),
            row("an SSOT of other tables", &[], &[(SSOT, concat!("[build.ratchet]\nmax_phase_", "scripts = 80\n"))], phases),
            row("negative file headroom", &[("headroom_files = 1", "headroom_files = -1"), ("max_files = 0", "max_files = 1")], &[], &headroom("ratchet_headroom_files", "-1")),
            row("file headroom in quotes", &[("headroom_files = 1", "headroom_files = \"5\""), ("max_files = 0", "max_files = 1")], &[], &headroom("ratchet_headroom_files", "'5'")),
            row("line headroom with a fraction", &[("lines_pct = 1", "lines_pct = 1.5")], &[], &headroom("ratchet_headroom_lines_pct", "1.5")),
            row("no file target", &[("target_tracked_files = 5\n", "")], &[], &integer("target_tracked_files", "None")),
            row("a file target in quotes", &[("target_tracked_files = 5", "target_tracked_files = \"5\"")], &[], &integer("target_tracked_files", "'5'")),
            row("a file target of zero", &[("target_bootstrap_files = 5", "target_bootstrap_files = 0")], &[], &integer("target_bootstrap_files", "0")),
            row("no sister target", &[("target_bootstrap_files = 5\n", "")], &[], &integer("target_bootstrap_files", "None")),
            row("a domain target in quotes", &[("target_files = 4", "target_files = \"4\"")], &[], &domain("target_files", "'4'")),
            row("a negative domain target", &[("target_files = 4", "target_files = -1")], &[], &domain("target_files", "-1")),
            row("a domain ceiling in quotes", &[("max_files = 4", "max_files = \"4\"")], &[], &domain("max_files", "'4'")),
            row("a domain without globs", &[("[\"*\"]", "[]")], &[], &format!("{globs}\n4 {homeless} (first: {SHELL})")),
            row("a glob that is no text", &[("[\"*\"]", "[\"*\", 1]")], &[], globs),
            row("a glob that does not parse", &[("[\"*\"]", "[\"[\"]")], &[], "cannot run: [legibility.file_budget] glob \"[\": Pattern syntax error..."),
            row("files no domain takes", &[("[\"*\"]", "[\"tools/*\"]")], &[], &format!("2 {homeless} (first: {SHELL})")),
            row("no budget", &[(&LIMITS[budget..], "")], &[], "[legibility.file_budget] is absent -- ADR-0030's 500-file budget is then bounded by nothing"),
            row("domain targets over the total", &[("target_tracked_files = 5", "target_tracked_files = 4")], &[], "[legibility.file_budget] domain targets sum to 5, over target_tracked_files = 4"),
            row("a domain left out of the order", &[("[\"ssot\", \"misc\"]", "[\"misc\", \"misc\"]")], &[], "[legibility.file_budget] order and domains disagree on: ssot"),
            row(
                "a name in the order without a domain",
                &[("\"misc\"]", "\"misc\", \"x\"]")],
                &[],
                &(["max_files must be a non-negative integer (got None)", "target_files must be a non-negative integer (got None)", "globs must be a non-empty list of strings"]
                    .map(|m| format!("[legibility.file_budget.domains.x].{m}\n"))
                    .concat()
                    + "[legibility.file_budget] order and domains disagree on: x"),
            ),
            row("no order", &[("order = [\"ssot\", \"misc\"]\n", "")], &[], &format!("[legibility.file_budget] needs a non-empty order list and domains table\n[legibility.file_budget] order and domains disagree on: ssot, misc\n5 {homeless} (first: {SHELL})")),
            of("no sister", "no sister checkout", &[], &[], "mios-bootstrap is not a checkout at /nonexistent (set MIOS_BOOTSTRAP_ROOT): its file budget cannot be measured"),
            of("sister inside", "a sister directory that is no checkout", &[], &[("sister/x", "then:")], "mios-bootstrap is not a checkout at ROOT/sister (set MIOS_BOOTSTRAP_ROOT): its file budget cannot be measured"),
            of("sister inside", "a sister git cannot list", &[], &[("sister/.git", "then:junk")], "git ls-files failed in ROOT/sister (exit 128)..."),
            row("a merge in progress", &[], &[("tools/test-a.py", "unmerged:")], "cannot run: 1 unmerged path(s) (first: tools/test-a.py) -- a mid-merge index has no single size; resolve the merge, then measure"),
            row("nothing tracked", &[], &[(".git/index", "gone:")], "cannot run: git ls-files listed no tracked file in ROOT..."),
            row("an index git cannot read", &[], &[(".git/index", "then:junk")], "cannot run: git ls-files failed in ROOT (exit 128)..."),
            row("not a checkout", &[], &[(".git", "gone:")], "cannot run: git ls-files failed in ROOT (exit 128)..."),
            row("no SSOT", &[], &[(SSOT, "gone:")], "cannot run: ROOT/usr/share/mios/mios.toml: No such file..."),
        ];
        let absent =
            |key: &str| format!("[legibility].{key} is absent -- no ceiling is configured");
        let ceilings = LIMITS[..budget].lines().filter(|l| l.starts_with("max_"));
        let ceilings: Vec<_> = ceilings.skip(1).collect();
        assert_eq!(ceilings.len(), 10);
        let key = |line: &str| line.split(' ').next().unwrap().to_owned();
        for line in &ceilings {
            let gone = format!("{line}\n");
            rows.push(row(
                &format!("without {line}"),
                &[(&gone, "")],
                &[],
                &absent(&key(line)),
            ));
        }
        let gone = ceilings.join("\n");
        let all: Vec<_> = ceilings.iter().map(|line| absent(&key(line))).collect();
        rows.push(row(
            "without any ceiling but the phases",
            &[(&gone, "")],
            &[],
            &all.join("\n"),
        ));

        let base: Pairs = &[
            (SSOT, LIMITS),
            (SHELL, "#\n"),
            ("automation/lib.sh", "# Generated; do not edit\n#\n"),
            ("tools/a.py", "x = 1\n"),
            ("tools/test-a.py", "x = 1\nx = 2\n"),
        ];
        let bases = ["whole", "findings", "no sister", "sister inside"].map(|check| (check, base));
        every(&bases, &rows, |check, root| {
            let bootstrap = match check {
                "no sister" => PathBuf::from("/nonexistent"),
                "sister inside" => root.join("sister"),
                _ => sister.path().to_owned(),
            };
            let mut found = legibility(root, &bootstrap).unwrap_or_else(Check::cannot_run);
            if check != "whole" {
                found.findings.retain(|f| !f.starts_with("[legibility] "));
            }
            found.report(check)
        });
    }

    /// Every ceiling the gates read, listed again so that dropping one from the check shows.
    const NAMES: &str = "legibility.max_tracked_files legibility.max_tracked_mb legibility.max_shell_lines \
        legibility.max_ps_lines legibility.max_tooling_python_lines legibility.max_libexec_verbs \
        legibility.max_top_level_entries legibility.max_directories legibility.max_tree_depth \
        legibility.max_automation_phases legibility.max_bootstrap_files docs.max_unmigrated_narrative \
        docs.max_overlong_hints docs.max_stale_refs docs.max_undocumented_components docs.max_stub_verb_pages \
        docs.max_retired_code_exemptions docs.harvest.max_files docs.harvest.max_words \
        resolver.max_key_divergence resolver.max_value_divergence testing.negative_coverage_exempt.max_exempt \
        langx.libexec_bash_ceiling ci.max_unclaimed_suites ci.max_tool_skips ci.max_exempt_suites \
        tests.max_leaked_fixtures tests.max_failure_path_leaks tests.max_checks_without_negative";

    #[test]
    fn headers_and_ceilings() {
        let header =
            |name: &str, files: Pairs, want: &str| row(name, "header-integrity", &[], files, want);
        let absorbed = "the shebang was absorbed into the AI-hint -- the file has no interpreter line any more";
        let folded = "a MIOS_* build directive was folded into the AI-hint instead of standing on its own line";
        let advice = "A header tagger must never consume line 1. Restore the shebang and the directive, then re-tag.";
        let one = "clean: 1 file header(s) inspected for an absorbed shebang or directive";
        let two = one.replace('1', "2");
        let floor = "testing.rust_coverage.crates.\"a.b\".floor";
        let ceilings: String = NAMES.split(' ').map(|n| format!("{n} = 0\n")).collect();
        let ceilings = format!("{ceilings}{floor} = 1.5\n");
        let ceiling = |name: &str, edit: Pairs, files: Pairs, want: &str| {
            row(name, "ratchet-ceilings-present", edit, files, want)
        };
        let unset = |name: &str| {
            let (table, key) = name.rsplit_once('.').unwrap();
            format!("[{table}].{key} is absent or not a nonnegative number -- the ratchet has no ceiling to compare against")
        };
        let set = "clean: every ratchet ceiling is set";
        let (words, no_words) = (
            "docs.harvest.max_words = 0",
            unset("docs.harvest.max_words"),
        );
        let no_floor = unset("testing.rust_coverage.crates.a.b.floor");
        let floor_line = format!("{floor} = 1.5");
        let none: Vec<_> = NAMES.split(' ').map(unset).collect();
        let mut rows = vec![
            header("a shebang, a hint and a directive", &[], one),
            header(
                "headers that swallowed line 1",
                &[
                    ("a.sh", "# AI-hint: !/usr/bin/env bash A probe.\n"),
                    ("b.sh", "#!/bin/sh\r\n# AI-hint: bash MIOS_APPLY=1 A probe.\r\n"),
                    ("c.py", "# AI-hint: MIOS_APPLY=1\n"),
                    ("d.py", "#\r#\r#\r#\r# AI-hint: ! fifth\n"),
                ],
                &format!("a.sh: {absorbed}\nb.sh: {folded}\nc.py: {folded}\nd.py: {absorbed}\n{advice}"),
            ),
            header("the sixth line", &[("a.sh", "#\n#\n#\n#\n#\n# AI-hint: !/bin/sh\n")], &two),
            header("files that are no text", &[("a", "# AI-hint: !/bin/sh\0"), ("b", "raw:# AI-hint: !/bin/sh\u{ff}")], one),
            header("a file git does not track", &[("a.sh", "then:# AI-hint: !/bin/sh\n")], one),
            header("a deleted file", &[("a.sh", "gone:# AI-hint: !/bin/sh\n")], one),
            header("every file deleted", &[("fine.sh", "gone:")], "cannot run: git listed 1 tracked file(s) but not one could be read (1 missing from the worktree), so no file header was inspected"),
            header("nothing tracked", &[(".git/index", "gone:")], "cannot run: cannot enumerate the tree (git ls-files listed no tracked file in ROOT..."),
            header("an index git cannot read", &[(".git/index", "then:junk")], "cannot run: cannot enumerate the tree (git ls-files failed in ROOT (exit 128)..."),
            ceiling("every ceiling set", &[], &[], set),
            ceiling("no ceiling set", &[], &[(SSOT, "")], &none.join("\n")),
            ceiling("a negative ceiling", &[(words, "docs.harvest.max_words = -1")], &[], &no_words),
            ceiling("a ceiling that is true", &[(words, "docs.harvest.max_words = true")], &[], &no_words),
            ceiling("a ceiling in quotes", &[(words, "docs.harvest.max_words = \"9\"")], &[], &no_words),
            ceiling("a ceiling nothing exceeds", &[(words, "docs.harvest.max_words = nan")], &[], &no_words),
            ceiling("an infinite ceiling", &[(words, "docs.harvest.max_words = inf")], &[], &no_words),
            ceiling("a ceiling with a fraction", &[(words, "docs.harvest.max_words = 0.5")], &[], set),
            ceiling("a crate without a floor", &[(&floor_line, "testing.rust_coverage.crates.\"a.b\".x = 1")], &[], &no_floor),
            ceiling("a crate that is no table", &[(&floor_line, "testing.rust_coverage.crates.\"a.b\" = 1")], &[], &no_floor),
            ceiling("crates that are no table", &[(&floor_line, "testing.rust_coverage.crates = 1")], &[], "cannot run: usr/share/mios/mios.toml [testing.rust_coverage.crates] is not a table"),
            ceiling("a coverage that is no table", &[(&floor_line, "testing.rust_coverage = 1")], &[], "cannot run: usr/share/mios/mios.toml [testing.rust_coverage] is not a table"),
            ceiling("no SSOT", &[], &[(SSOT, "gone:")], "cannot run: ROOT/usr/share/mios/mios.toml: No such file..."),
        ];
        rows.extend(NAMES.split(' ').map(|name| {
            ceiling(
                &format!("without {name}"),
                &[(&format!("{name} = 0\n"), "")],
                &[],
                &unset(name),
            )
        }));
        let bases: [(&str, Pairs); 2] = [
            (
                "header-integrity",
                &[("fine.sh", "#!/bin/sh\n# AI-hint: Runs.\n# MIOS_A=1\n")],
            ),
            ("ratchet-ceilings-present", &[(SSOT, &ceilings)]),
        ];
        every(&bases, &rows, |name, root| {
            let (_, check) = CHECKS.iter().find(|c| c.0 == name).unwrap();
            let ctx = Ctx {
                root: root.to_owned(),
                args: Vec::new(),
            };
            check(&ctx).report(name)
        });
        // No gate step runs this check, so the shipped SSOT is held to it here.
        let shipped = ssot(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")).unwrap();
        let missing = missing_ceilings(&shipped).unwrap().findings;
        assert!(missing.is_empty(), "shipped: {}", missing.join("\n"));
    }

    #[test]
    fn the_archive_verdict_is_the_comparing_programs() {
        let ask = "[ \"$1 $2 $3\" = 'archive --check --root' ] && [ -d \"$4\" ] && ";
        let (built, debug) = (
            "tools/native/target/release/mios-gen",
            "tools/native/target/debug/mios-gen",
        );
        let rows = [
            (
                "it holds",
                "bin/mios-gen",
                0o755,
                format!("{ask}echo holds"),
                "clean: holds",
            ),
            (
                "it reports only on stderr",
                "bin/mios-gen",
                0o755,
                "echo holds >&2".into(),
                "clean: holds",
            ),
            (
                "it differs",
                "bin/mios-gen",
                0o755,
                "echo 'extra: x'; echo why >&2; exit 1".into(),
                "extra: x\nwhy",
            ),
            (
                "it cannot compare",
                "bin/mios-gen",
                0o755,
                "echo shallow; exit 2".into(),
                "cannot run: shallow",
            ),
            (
                "another status",
                "bin/mios-gen",
                0o755,
                "echo odd; exit 7".into(),
                "odd",
            ),
            (
                "silence",
                "bin/mios-gen",
                0o755,
                "exit 0".into(),
                "cannot run: ROOT/bin/mios-gen archive --check exited 0 with no output",
            ),
            (
                "a signal",
                "bin/mios-gen",
                0o755,
                "kill -9 $$".into(),
                "cannot run: ROOT/bin/mios-gen archive --check exited -9 with no output",
            ),
            (
                "not executable",
                "bin/mios-gen",
                0o644,
                "echo holds".into(),
                "cannot run: configured mios-gen is missing or not executable: ROOT/bin/mios-gen",
            ),
            (
                "not in the catalog",
                "bin/other",
                0o755,
                "echo holds".into(),
                "cannot run: configured mios-gen is missing or not executable: ROOT/bin/mios-gen",
            ),
            (
                "a release build, no catalog",
                built,
                0o755,
                format!("{ask}echo holds"),
                "clean: holds",
            ),
            (
                "a debug build, no catalog",
                debug,
                0o755,
                "echo holds".into(),
                "clean: holds",
            ),
        ];
        agree(rows.map(|(name, at, mode, script, want)| {
            let tmp = tempfile::tempdir().unwrap();
            let gen = tmp.path().join(at);
            std::fs::create_dir_all(gen.parent().unwrap()).unwrap();
            std::fs::write(&gen, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&gen, PermissionsExt::from_mode(mode)).unwrap();
            let bin = tmp.path().join("bin");
            let catalog = at.starts_with("bin/").then_some(&*bin);
            // Another test's fork can briefly hold the just-written script open.
            let got = loop {
                let check = compare_archive(tmp.path(), catalog);
                let held = check.cannot_run.as_ref();
                if !held.is_some_and(|why| why.contains("Text file busy")) {
                    break said(check.report("legacy-archive"), tmp.path());
                }
            };
            (name.to_owned(), got, want.to_owned())
        }));
    }
}
