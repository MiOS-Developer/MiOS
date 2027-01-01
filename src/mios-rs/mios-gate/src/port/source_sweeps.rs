// AI-hint: Checks that sweep the sources: workspaces, shims, spelling, vendored programs, environment and unit reports.
// AI-related: automation/98-drift-checks.sh, src/mios-rs/mios-gate/src/port/support.rs
use super::ci_suites::{set, truthy};
use super::registrations::{git, lines, newlines};
use super::support::{
    at, ls_files, present, repr_str, ssot, strings, text, text_lossy, toml_file, toml_text,
};
use super::support::{under, Check, Ctx, SSOT};
use super::unit_files::{list, names, QUADLETS};
use super::Named;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use toml::Value;

pub const CHECKS: &[Named] = &[
    ("cat-ssot", |ctx| or_not_run(cat(ctx))),
    ("github-slug-casing", |ctx| or_not_run(slug_casing(ctx))),
    ("langx-shim-retirement", |ctx| {
        let unread = |why| format!("could not evaluate mios.toml [langx]: {why}");
        or_not_run(shims(ctx).map_err(unread))
    }),
    ("native-workspace-gated", |ctx| or_not_run(workspaces(ctx))),
    ("ps-env-parity", |ctx| or_not_run(ps_env(ctx))),
    ("rust-quality", |ctx| {
        let unread = |why| format!("[drift.rust_quality] unreadable in mios.toml: {why}");
        or_not_run(rust_quality(ctx).map_err(unread))
    }),
    ("units-verify", |ctx| or_not_run(units_verify(ctx))),
    ("windows-exe-provenance", |ctx| {
        or_not_run(windows_exes(ctx))
    }),
];

fn or_not_run(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// The one list of models that the image carries; [cat].models names it.
const BAKED: &str = "ai.bake_models";

/// Operand: `[TOML]`, read in place of the vendor mios.toml.
fn cat(ctx: &Ctx) -> Result<Check, String> {
    let default = ctx.root.join(SSOT);
    let ssot = toml_file(ctx.args.first().map_or(&default, |p| Path::new(p)))?;
    let mut bad = Vec::new();
    if let Some(cat) = ssot.get("cat").and_then(Value::as_table) {
        for key in ["drivepath", "medicatver", "cache_path"] {
            match set(cat, key) {
                None => bad.push(format!("[cat].{key} missing")),
                value if value != at(&ssot, &format!("field.{key}")) => {
                    bad.push(format!("[cat].{key} differs from [field].{key}"));
                }
                _ => {}
            }
        }
        let models = set(cat, "models");
        if models.is_none() {
            bad.push("[cat].models missing".into());
        }
        for (table, key) in [
            ("repo_partition", "label"),
            ("data_partition", "label"),
            ("data_partition", "min_disk_gb"),
        ] {
            let table_value = cat.get(table).and_then(Value::as_table);
            if table_value.and_then(|t| set(t, key)).is_none() {
                bad.push(format!("[cat.{table}].{key} missing"));
            }
        }
        if let Some(models) = models {
            let name = models.as_str().ok_or("[cat].models is not a key name")?;
            if name != BAKED {
                bad.push(format!("[cat].models must reference {BAKED}"));
            }
            if !at(&ssot, name).is_some_and(truthy) {
                bad.push(format!("[cat].models -> {name} does not resolve"));
            }
        }
    } else {
        bad.push("[cat] block missing".into());
    }
    if !at(&ssot, "colors.canvas").is_some_and(truthy) {
        bad.push("[colors] missing or has no canvas".into());
    }
    let finding = (!bad.is_empty()).then(|| bad.join("; "));
    Ok(Check::of(
        finding.into_iter().collect(),
        "[cat] and [colors] resolve",
    ))
}

/// Fewer files than this means the listing is wrong, not that the tree is clean.
const FEWEST_SOURCES: usize = 100;

/// Only the MiOS org must be lowercase: upstream orgs are legitimately mixed-case.
fn slug_casing(ctx: &Ctx) -> Result<Check, String> {
    let no_org = "cannot read the org from [image].name";
    let ssot = ssot(&ctx.root).map_err(|why| format!("{no_org}: {why}"))?;
    let name = at(&ssot, "image.name").and_then(Value::as_str);
    let org = name.and_then(|n| n.split('/').nth(1)).unwrap_or_default();
    if org.is_empty() {
        return Err(no_org.into());
    }
    let listing = ls_files(&ctx.root, &["-z", "-c", "-o", "--exclude-standard"])?;
    let files = || listing.split(|b| *b == 0).filter(|f| !f.is_empty());
    let scanned = files().filter(|f| !f.ends_with(b".md")).count();
    if scanned < FEWEST_SOURCES {
        return Err(format!(
            "scanned only {scanned} files -- the subject list is wrong"
        ));
    }
    let slug = regex(&format!(
        r"(?:ghcr\.io|raw\.githubusercontent\.com|github\.com)/(?i-u:{})",
        regex::escape(org)
    ))?;
    let canonical = format!("/{org}");
    let exempt = |hit: &str| {
        hit.contains(&canonical)
            || hit.contains(".md:")
            || hit.contains("usr/share/doc/mios/knowledge")
            || hit.starts_with("automation/manifest.json:")
    };
    let mut findings = Vec::new();
    for file in files() {
        let path = ctx.root.join(OsStr::from_bytes(file));
        let file = String::from_utf8_lossy(file);
        // A deleted file, a dangling link or a nested repository has no content here.
        if !path.is_file() {
            continue;
        }
        let body = text_lossy(&path).map_err(|e| format!("{file}: {e}"))?;
        if body.contains('\0') {
            continue;
        }
        let lines = body.lines().enumerate().filter(|(_, l)| slug.is_match(l));
        let hits = lines.map(|(i, line)| format!("{file}:{}:{line}", i + 1));
        findings.extend(
            hits.filter(|hit| !exempt(hit))
                .map(|hit| format!("MiOS org slug is not the canonical '{org}': {hit}")),
        );
    }
    Ok(Check::of(
        findings,
        format!("{scanned} file(s) scanned; the {org} org slug is canonical everywhere"),
    ))
}

/// What a script does beyond starting its program, if anything.
fn logic(path: &Path, limit: usize) -> Result<Option<String>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let body = text_lossy(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let body = newlines(&body);
    let code = lines(&body).map(str::trim);
    let code: Vec<_> = code
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if code.len() > limit {
        let lines = code.len();
        return Ok(Some(format!("has {lines} code lines (shim limit {limit})")));
    }
    let start = regex(r"^(set\s+-[a-z]+.*|exec\s+\S.*)$")?;
    let other = code.iter().find(|l| !start.is_match(l));
    Ok(other.map(|line| {
        let shown: String = line.chars().take(60).collect();
        format!("carries logic behind its shim: {shown}")
    }))
}

fn shims(ctx: &Ctx) -> Result<Check, String> {
    let ssot = ssot(&ctx.root)?;
    let limit = match at(&ssot, "langx.shim_max_lines") {
        None => 15,
        Some(limit) => limit
            .as_integer()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("shim_max_lines is not a count")?,
    };
    let mut findings = Vec::new();
    let none = toml::Table::new();
    let migration = match ssot.get("migration") {
        None => &none,
        Some(migration) => migration.as_table().ok_or("migration is not a table")?,
    };
    let ported = match at(&ssot, "langx.ported") {
        None => &none,
        Some(ported) => ported.as_table().ok_or("ported is not a table")?,
    };
    for (name, entry) in ported {
        let entry = entry
            .as_table()
            .ok_or_else(|| format!("ported.{name} is not a table"))?;
        let field = |key| entry.get(key).and_then(Value::as_str).unwrap_or_default();
        if migration.get(field("toggle")).and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let (fixture, bash) = (field("fixture"), field("bash"));
        if fixture.is_empty() || !ctx.root.join(fixture).is_file() {
            findings.push(format!(
                "{name}: rust-defaulted but golden-parity fixture missing ({fixture})"
            ));
        }
        if let Some(why) = logic(&ctx.root.join(bash), limit)? {
            findings.push(format!("{name}: rust-defaulted but {bash} {why}"));
        }
    }
    let retired = list(&ssot, "langx.retired")?;
    for rel in &retired {
        if let Some(why) = logic(&ctx.root.join(rel), limit)? {
            findings.push(format!("retired tool reappeared: {rel} {why}"));
        }
    }
    // A tree that is no checkout has no committed list to compare.
    if ctx.root.join(".git").exists() {
        match git(&ctx.root, &["show", &format!("HEAD:{SSOT}")]) {
            Err(_) => findings.push(
                "git cannot show the committed [langx].retired, so append-only is unverified"
                    .into(),
            ),
            Ok(body) => match toml_text(&body).and_then(|old| list(&old, "langx.retired")) {
                Err(why) => findings.push(format!(
                    "the committed [langx].retired is unreadable, so append-only is unverified: {}",
                    why.lines().next().unwrap_or_default()
                )),
                Ok(old) => findings.extend(
                    old.iter()
                        .filter(|rel| !retired.contains(rel))
                        .map(|rel| format!("[langx].retired is append-only; dropped: {rel}")),
                ),
            },
        }
    }
    Ok(Check::of(
        findings,
        "no rust-defaulted verb keeps a fat bash body",
    ))
}

/// Runs the cargo named by the check's operand, or the one on PATH, in `dir`.
fn cargo(ctx: &Ctx, dir: &Path, args: &[&str]) -> Result<Output, String> {
    let program = ctx.args.first().map_or("cargo", String::as_str);
    let mut run = Command::new(program);
    // The caller's tree is not the one that the crates' own tests are about.
    run.args(args)
        .current_dir(dir)
        .env_remove("MIOS_DRIFT_ROOT");
    let run = run.output();
    run.map_err(|e| format!("cargo could not be run ({program}): {e}"))
}

/// The directories below `dir`, itself excluded, that hold a Cargo.toml.
fn crate_dirs(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
    let unlisted = |e| format!("{}: {e}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(unlisted)? {
        let entry = entry.map_err(unlisted)?;
        let skip = ["target", ".cargo", ".git", "node_modules"];
        let name = entry.file_name();
        let path = entry.path();
        if skip.iter().any(|s| name == *s) || path.is_symlink() || !path.is_dir() {
            continue;
        }
        if path.join("Cargo.toml").exists() {
            found.push(path.clone());
        }
        crate_dirs(&path, found)?;
    }
    Ok(())
}

/// The crate directories below `dir` that its workspace does not name.
fn strays(ctx: &Ctx, dir: &Path, ws: &str) -> Result<Vec<String>, String> {
    let manifest = dir.join("Cargo.toml");
    let manifest = manifest.to_str().ok_or("the path is not text")?;
    let describe = [
        "metadata",
        "--no-deps",
        "--offline",
        "--format-version",
        "1",
    ];
    let args = [&describe[..], &["--manifest-path", manifest]].concat();
    // Run from here, so that a relative program still names the same file.
    let out = cargo(ctx, Path::new("."), &args)?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        let last = why.trim_end().lines().last().unwrap_or("no message");
        return Err(format!("cargo metadata failed for {ws}/Cargo.toml: {last}"));
    }
    let uncompared = |why| format!("could not compare crate dirs with members for {ws}: {why}");
    let metadata: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| uncompared(e.to_string()))?;
    let packages = metadata["packages"].as_array();
    let members: BTreeSet<PathBuf> = packages
        .ok_or_else(|| uncompared("no packages".into()))?
        .iter()
        .filter_map(|p| Path::new(p["manifest_path"].as_str()?).parent())
        .filter_map(|p| p.canonicalize().ok())
        .collect();
    let mut found = Vec::new();
    crate_dirs(dir, &mut found).map_err(uncompared)?;
    found.sort();
    let stray = |p: &&PathBuf| !p.canonicalize().is_ok_and(|p| members.contains(&p));
    Ok(found.iter().filter(stray).map(|p| under(p, dir)).collect())
}

/// Operand: `[CARGO]`.
fn workspaces(ctx: &Ctx) -> Result<Check, String> {
    let mut findings = Vec::new();
    let mut count = 0;
    for ws in ["tools/native", "src/mios-rs"] {
        let dir = ctx.root.join(ws);
        if !present(&ctx.root, &dir.join("Cargo.toml"))? {
            continue;
        }
        count += 1;
        match strays(ctx, &dir, ws) {
            Err(why) => findings.push(why),
            Ok(strays) => findings.extend(strays.iter().map(|dir| format!("{ws}/{dir} has a Cargo.toml but is not a workspace member -- clippy, fmt, deny and tests never see it; add it to members (SSOT [cargo] generator)"))),
        }
    }
    let step = regex(r"^\s*cargo test --workspace(?:\s|$)")?;
    let mut steps = 0;
    for name in names(&ctx.root, ".github/workflows")? {
        let path = ctx.root.join(".github/workflows").join(&name);
        if name.ends_with(".yml") && !name.starts_with('.') && path.is_file() {
            let body = text_lossy(&path).map_err(|e| format!("{name}: {e}"))?;
            steps += body.lines().filter(|l| step.is_match(l)).count();
        }
    }
    if steps < count {
        findings.push(format!("CI workflows run cargo test --workspace {steps} time(s) for {count} workspaces -- every workspace needs its own step"));
    }
    Ok(Check::of(
        findings,
        format!("{count} workspaces fully member-covered; CI runs cargo test --workspace ({steps} steps)"),
    ))
}

/// Operand: SNAPSHOT, what mios-env-snapshot.ps1 printed.
fn ps_env(ctx: &Ctx) -> Result<Check, String> {
    let snapshot = ctx
        .args
        .first()
        .ok_or("no environment snapshot was given")?;
    let read = |path: &Path| text(path).map(|t| newlines(&t));
    let pairs = |path: &Path| -> Result<BTreeMap<String, String>, String> {
        let body = read(path)?;
        let lines = body.split('\n').filter(|l| !l.starts_with('#'));
        let pairs = lines.filter_map(|l| l.split_once('='));
        Ok(pairs.map(|(k, v)| (k.into(), v.into())).collect())
    };
    let reference = ctx.root.join("usr/share/mios/reference");
    let baseline = pairs(&reference.join("env-baseline.txt"))?;
    let windows = pairs(Path::new(snapshot))?;
    let known = read(&reference.join("ps-env-parity-known-drift.txt"))?;
    let known: BTreeSet<_> = known.lines().filter(|l| !l.starts_with('#')).collect();
    let known: BTreeSet<_> = known.into_iter().map(str::trim).collect();
    let shown = |value: &str| repr_str(&value.chars().take(60).collect::<String>());
    let findings = baseline.iter().filter_map(|(key, want)| {
        let got = windows.get(key)?;
        (got != want && !known.contains(key.as_str())).then(|| {
            let (want, got) = (shown(want), shown(got));
            format!("{key}: baseline={want} globals.ps1={got}")
        })
    });
    Ok(Check::of(
        findings.collect(),
        "globals.ps1 matches env-baseline.txt on shared keys",
    ))
}

/// A failed command's finding is its verdict, then the lines of its output worth showing.
/// Operand: `[CARGO]`.
fn rust_quality(ctx: &Ctx) -> Result<Check, String> {
    let ssot = ssot(&ctx.root)?;
    let setting = |key: &str| list(&ssot, &format!("drift.rust_quality.{key}"));
    let workspaces = setting("workspaces")?;
    let excluded = setting("exclude_crates")?;
    let denied = setting("deny_lints")?;
    let denying = setting("deny_lint_workspaces")?;
    if workspaces.is_empty() {
        let finding = "[drift.rust_quality].workspaces is empty in mios.toml";
        return Ok(Check::of(vec![finding.into()], ""));
    }
    let problem = regex("^(error|warning)")?;
    let failure = regex("^(error|test result: FAILED|failures:)")?;
    let mut findings = Vec::new();
    for ws in &workspaces {
        let dir = ctx.root.join(ws);
        let Ok(manifest) = text(&dir.join("Cargo.toml")) else {
            findings.push(format!("{ws}/Cargo.toml is missing"));
            continue;
        };
        // --exclude for a non-member is a cargo error.
        let excluded = excluded.iter().filter(|name| manifest.contains(*name));
        let excluded: Vec<&str> = excluded.flat_map(|name| ["--exclude", name]).collect();
        let lints = if denying.contains(ws) {
            &denied[..]
        } else {
            &[]
        };
        let lints = lints.iter().flat_map(|lint| ["-D", lint]);
        let mut clippy = [&["clippy", "--workspace"], &excluded[..]].concat();
        clippy.extend(["--", "-D", "warnings"].into_iter().chain(lints));
        let test = [&["test", "--workspace"], &excluded[..]].concat();
        let commands: [(&[&str], Option<&Regex>, String); 3] = [
            (
                &["fmt", "--all", "--", "--check"],
                None,
                format!("{ws} is not rustfmt-clean -- run: cd {ws} && cargo fmt --all"),
            ),
            (
                &clippy,
                Some(&problem),
                format!("{ws} clippy -D warnings failed"),
            ),
            (&test, Some(&failure), format!("{ws} cargo test failed")),
        ];
        for (args, shown, verdict) in commands {
            let told = match cargo(ctx, &dir, args) {
                Ok(out) if out.status.success() => continue,
                Ok(out) => [out.stdout, out.stderr].concat(),
                Err(why) => why.into_bytes(),
            };
            let told = String::from_utf8_lossy(&told);
            let told = told.lines().filter(|l| shown.is_none_or(|s| s.is_match(l)));
            let lines: Vec<_> = [&*verdict].into_iter().chain(told.take(10)).collect();
            findings.push(lines.join("\n"));
        }
    }
    let summary = format!("Rust quality gate green: {}", workspaces.join(" "));
    Ok(Check::of(findings, summary))
}

/// Operand: REPORT, what `systemd-analyze verify` printed about the units.
fn units_verify(ctx: &Ctx) -> Result<Check, String> {
    let report = ctx.args.first().ok_or("no report was given")?;
    let ssot = ssot(&ctx.root)?;
    let ignored = list(&ssot, "drift.units_verify.ignore")?;
    let ignored = ignored.iter().map(|p| regex(p));
    let ignored = ignored.collect::<Result<Vec<_>, _>>()?;
    let mut known: BTreeSet<_> = list(&ssot, "drift.units_verify.external_units")?
        .into_iter()
        .collect();
    for file in names(&ctx.root, QUADLETS)? {
        match file.rsplit_once('.') {
            Some((base, "container" | "kube")) => known.insert(format!("{base}.service")),
            Some((base, kind @ ("pod" | "network" | "volume"))) => {
                known.insert(format!("{base}-{kind}.service"))
            }
            _ => false,
        };
    }
    let missing = regex(r"Unit (\S+) not found")?;
    let external = |line: &str| {
        let unit = missing.captures(line);
        unit.is_some_and(|unit| known.contains(&unit[1]))
    };
    let body = text_lossy(Path::new(report)).map_err(|e| format!("{report}: {e}"))?;
    let body = newlines(&body);
    let problems = lines(&body).filter(|line| {
        !line.trim().is_empty() && !ignored.iter().any(|r| r.is_match(line)) && !external(line)
    });
    Ok(Check::of(
        problems.map(str::to_owned).collect(),
        "every unit is sound",
    ))
}

fn windows_exes(ctx: &Ctx) -> Result<Check, String> {
    const DIR: &str = "usr/share/mios/windows";
    if !present(&ctx.root, &ctx.root.join(DIR))? {
        return Ok(Check::pass(format!("skipped: this tree has no {DIR}")));
    }
    let files = names(&ctx.root, DIR)?;
    // Without a readable list nothing is exempt.
    let exempt = ssot(&ctx.root)
        .map(|ssot| strings(&ssot, "security.windows_binaries.source_exempt"))
        .unwrap_or_default();
    let mut check =
        Check::pass("All tracked Windows .exe binaries have verifiable source provenance");
    for exe in files.iter().filter(|f| !f.starts_with('.')) {
        let dir = ctx.root.join(DIR);
        let Some(base) = exe.strip_suffix(".exe") else {
            continue;
        };
        if !dir.join(exe).is_file() || dir.join(format!("{base}.cs")).is_file() {
            continue;
        }
        if exempt.contains(exe) {
            check.notes.push(format!("NOTE: {exe} has no in-repo source (declared in [security.windows_binaries].source_exempt)"));
        } else {
            check.findings.push(format!(
                "Tracked Windows binary {exe} lacks reproducible source build (ADR-0003 violation)"
            ));
        }
    }
    Ok(check)
}

#[cfg(test)]
mod tests {
    use super::super::data_safety::planted::{verify, Do, Do::*, Row};
    use super::*;

    const TOML: &str = r#"
[image]
name = "ghcr.io/acme-dev/app"
[cat]
drivepath = "D"
medicatver = "1"
cache_path = "x"
models = "ai.bake_models"
[cat.repo_partition]
label = "R"
[cat.data_partition]
label = "D"
min_disk_gb = 512
[field]
drivepath = "D"
medicatver = "1"
cache_path = "x"
[ai]
bake_models = ["m"]
[colors]
canvas = "000000"
[migration]
on = true
off = false
[langx]
shim_max_lines = 2
retired = ["bin/gone"]
[langx.ported.tool]
toggle = "on"
bash = "bin/tool"
fixture = "tool.json"
[langx.ported.other]
toggle = "off"
bash = "bin/fat"
[drift.units_verify]
external_units = ["up@one.service"]
ignore = ["is not executable", 'parse .*\$\{A_']
[drift.rust_quality]
workspaces = ["one", "two"]
exclude_crates = ["left-out"]
deny_lints = ["clippy::unwrap_used"]
deny_lint_workspaces = ["one"]
[security.windows_binaries]
source_exempt = ["old.exe"]
"#;
    const FAT: &str = "bin/fat";
    const TOOL: &str = "bin/tool";
    const NATIVE: &str = "tools/native/Cargo.toml";
    const WORKFLOW: &str = ".github/workflows/a.yml";
    const BASELINE: &str = "usr/share/mios/reference/env-baseline.txt";
    const KNOWN: &str = "usr/share/mios/reference/ps-env-parity-known-drift.txt";
    const PACKAGE: &str = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    const TREE: &[(&str, &str)] = &[
        (SSOT, TOML),
        (FAT, "echo 1\necho 2\necho 3\n"),
        (TOOL, "#!/bin/sh\n\n# why\nset -e\n  exec x \"$@\"\n"),
        ("tool.json", "{}"),
        (NATIVE, "[workspace]\nresolver = \"2\"\nmembers = [\"a\"]\n"),
        ("tools/native/a/Cargo.toml", PACKAGE),
        ("tools/native/a/src/lib.rs", ""),
        (WORKFLOW, "run: |\n  cargo test --workspace\n  cargo test --workspaces\n"),
        ("usr/share/containers/systemd/c.container", ""),
        ("usr/share/containers/systemd/p.pod", ""),
        ("usr/share/containers/systemd/n.network", ""),
        ("usr/share/containers/systemd/v.volume", ""),
        ("usr/share/containers/systemd/k.kube", ""),
        ("report", "a: Unit up@one.service not found.\nUnit c.service not found.\nUnit p-pod.service not found.\nUnit n-network.service not found.\nUnit v-volume.service not found.\nUnit k.service not found.\nx is not executable\n\n  \nparse 'b ${A_X}'\n"),
        (BASELINE, "# X=1\nA=1\nB=a=b\nK=1\nHERE=1\nnone\n"),
        (KNOWN, "# A\n K \n"),
        ("snapshot", "A=1\r\nB=a=b\r\nK=2\r\nTHERE=1\r\n"),
        ("usr/share/mios/windows/tool.exe", "MZ"),
        ("usr/share/mios/windows/tool.cs", ""),
        ("usr/share/mios/windows/build/deep.exe", "MZ"),
    ];
    const NO_TOML: &str = "cannot run: <root>/usr/share/mios/mios.toml: No such file*";

    #[test]
    fn each_planted_fault_is_named_exactly() {
        const CAT: &str = "cat-ssot";
        const EXES: &str = "windows-exe-provenance";
        const LANGX: &str = "langx-shim-retirement";
        const MEMBERS: &str = "native-workspace-gated";
        const PS: &str = "ps-env-parity";
        const RUST: &str = "rust-quality";
        const SLUG: &str = "github-slug-casing";
        const UNITS: &str = "units-verify";
        const CAT_OK: &[&str] = &["clean: [cat] and [colors] resolve"];
        const LANGX_OK: &[&str] = &["clean: no rust-defaulted verb keeps a fat bash body"];
        const MEMBERS_OK: &[&str] = &[
            "clean: 1 workspaces fully member-covered; CI runs cargo test --workspace (1 steps)",
        ];
        const PS_OK: &[&str] = &["clean: globals.ps1 matches env-baseline.txt on shared keys"];
        const UNITS_OK: &[&str] = &["clean: every unit is sound"];
        const REPORT: Do = Args(&["<root>/report"]);
        const SNAPSHOT: Do = Args(&["<root>/snapshot"]);
        const NO_STEP: &str = "CI workflows run cargo test --workspace 0 time(s) for 1 workspaces -- every workspace needs its own step";

        let many: Vec<String> = (0..100).map(|n| format!("many/{n}.txt")).collect();
        let slugs = |lines: &[&str]| -> String {
            // Assembled here so that this file holds no such slug.
            lines
                .iter()
                .map(|l| l.replace("HUB", "github.com") + "\n")
                .collect()
        };
        let wrong = slugs(&[
            "https://HUB/Acme-Dev/a",
            "HUB/other/a",
            "ghcr.io/ACME-DEV",
            "HUB/NVIDIA/a",
        ]);
        let mixed = slugs(&["HUB/Acme-Dev HUB/acme-dev", "HUB/Acme-Dev a.md: b"]);
        let binary = format!("\0{wrong}");
        let slug_found = [
            format!(
                "MiOS org slug is not the canonical 'acme-dev': a.txt:1:{}",
                wrong.lines().next().unwrap()
            ),
            "MiOS org slug is not the canonical 'acme-dev': a.txt:3:ghcr.io/ACME-DEV".to_owned(),
        ];
        let slug_found: Vec<&str> = slug_found.iter().map(String::as_str).collect();
        let slug_ok = |files: usize| {
            format!("clean: {files} file(s) scanned; the acme-dev org slug is canonical everywhere")
        };
        let (slug_clean, slug_one, slug_two) = (slug_ok(120), slug_ok(121), slug_ok(122));
        let long = format!("LONG={}\n", "x".repeat(70));
        let long_found = format!("LONG: baseline='{}' globals.ps1='y'", "x".repeat(60));

        let rows: &[Row] = &[
            ("every key", CAT, &[], CAT_OK),
            (
                "keys gone, empty and apart",
                CAT,
                &[
                    Swap(SSOT, "[cat]\ndrivepath = \"D\"", "[cat]\ndrivepath = \"E\""),
                    Swap(SSOT, "[cat]\ndrivepath = \"E\"\nmedicatver = \"1\"", "[cat]\ndrivepath = \"E\"\nmedicatver = \"\""),
                    Swap(SSOT, "min_disk_gb = 512", "min_disk_gb = 0"),
                    Swap(SSOT, "label = \"R\"", ""),
                    Swap(SSOT, "bake_models = [\"m\"]", "bake_models = []"),
                    Swap(SSOT, "canvas", "other"),
                ],
                &["[cat].drivepath differs from [field].drivepath; [cat].medicatver missing; [cat.repo_partition].label missing; [cat.data_partition].min_disk_gb missing; [cat].models -> ai.bake_models does not resolve; [colors] missing or has no canvas"],
            ),
            (
                "no models",
                CAT,
                &[Swap(SSOT, "models = \"ai.bake_models\"", "")],
                &["[cat].models missing"],
            ),
            (
                "another list of models",
                CAT,
                &[Swap(SSOT, "models = \"ai.bake_models\"", "models = \"cat.drivepath\"")],
                &["[cat].models must reference ai.bake_models"],
            ),
            (
                "neither table",
                CAT,
                &[Write("x.toml", "a = 1\n"), Args(&["<root>/x.toml"])],
                &["[cat] block missing; [colors] missing or has no canvas"],
            ),
            ("a named file that is gone", CAT, &[Args(&["<root>/x.toml"])], &["cannot run: <root>/x.toml: No such file*"]),
            ("no mios.toml", CAT, &[Gone(SSOT)], &[NO_TOML]),
            ("shims only", LANGX, &[Committed], LANGX_OK),
            (
                "a body over the limit and no fixture",
                LANGX,
                &[Write(TOOL, "a\nb\nc\n"), Without("tool.json"), Committed],
                &[
                    "tool: rust-defaulted but golden-parity fixture missing (tool.json)",
                    "tool: rust-defaulted but bin/tool has 3 code lines (shim limit 2)",
                ],
            ),
            (
                "a short body with logic",
                LANGX,
                &[Write(TOOL, "#!/bin/sh\nif x; then y; fi\n"), Committed],
                &["tool: rust-defaulted but bin/tool carries logic behind its shim: if x; then y; fi"],
            ),
            (
                "toggles of another kind",
                LANGX,
                &[Swap(SSOT, "[migration]\non = true\noff = false\n", ""), Swap(SSOT, "\n[image]", "migration = 1\n[image]")],
                &["cannot run: could not evaluate mios.toml [langx]: migration is not a table"],
            ),
            (
                "a line a form feed starts",
                LANGX,
                &[Write(TOOL, "exec x\x0cy\n"), Committed],
                &["tool: rust-defaulted but bin/tool carries logic behind its shim: y"],
            ),
            ("no body left", LANGX, &[Without(TOOL), Committed], LANGX_OK),
            (
                "a retired tool is back",
                LANGX,
                &[Write("bin/gone", "echo\n"), Committed],
                &["retired tool reappeared: bin/gone carries logic behind its shim: echo"],
            ),
            (
                "a retired tool forgotten",
                LANGX,
                &[Committed, Untracked(SSOT, "[langx]\nretired = []\n")],
                &["[langx].retired is append-only; dropped: bin/gone"],
            ),
            (
                "nothing committed",
                LANGX,
                &[],
                &["git cannot show the committed [langx].retired, so append-only is unverified"],
            ),
            (
                "a committed file that is not TOML",
                LANGX,
                &[Write(SSOT, "a ="), Committed, Untracked(SSOT, "[langx]\n")],
                &["the committed [langx].retired is unreadable, so append-only is unverified: *"],
            ),
            ("no checkout", LANGX, &[Gone(".git")], LANGX_OK),
            (
                "a body that cannot be read",
                LANGX,
                &[Without(TOOL), Write("bin/tool/x", ""), Committed],
                &["cannot run: could not evaluate mios.toml [langx]: <root>/bin/tool: Is a directory*"],
            ),
            (
                "no mios.toml",
                LANGX,
                &[Gone(SSOT)],
                &["cannot run: could not evaluate mios.toml [langx]: <root>/usr/share/mios/mios.toml: No such file*"],
            ),
            ("every crate a member", MEMBERS, &[], MEMBERS_OK),
            (
                "crates outside the members",
                MEMBERS,
                &[
                    Write("tools/native/b/c/Cargo.toml", ""),
                    Write("tools/native/vendored/Cargo.toml", ""),
                ],
                &[
                    "tools/native/b/c has a Cargo.toml but is not a workspace member -- clippy, fmt, deny and tests never see it; add it to members (SSOT [cargo] generator)",
                    "tools/native/vendored has a Cargo.toml but is not a workspace member*",
                ],
            ),
            (
                "crates in build directories",
                MEMBERS,
                &[
                    Write("tools/native/target/b/Cargo.toml", ""),
                    Write("tools/native/node_modules/b/Cargo.toml", ""),
                ],
                MEMBERS_OK,
            ),
            (
                "a second workspace without its step",
                MEMBERS,
                &[
                    Write("src/mios-rs/Cargo.toml", "[workspace]\nresolver = \"2\"\n"),
                ],
                &["CI workflows run cargo test --workspace 1 time(s) for 2 workspaces -- every workspace needs its own step"],
            ),
            (
                "a step in a hidden workflow",
                MEMBERS,
                &[Without(WORKFLOW), Write(".github/workflows/.a.yml", "cargo test --workspace\n")],
                &[NO_STEP],
            ),
            ("no workflow", MEMBERS, &[Without(".github")], &[NO_STEP]),
            (
                "a manifest cargo refuses",
                MEMBERS,
                &[Write(NATIVE, "[")],
                &["cargo metadata failed for tools/native/Cargo.toml: *"],
            ),
            (
                "a cargo that describes nothing",
                MEMBERS,
                &[Args(&["true"])],
                &["could not compare crate dirs with members for tools/native: *"],
            ),
            (
                "no cargo",
                MEMBERS,
                &[Args(&["<root>/none"])],
                &["cargo could not be run (<root>/none): No such file*"],
            ),
            ("equal, or known to differ", PS, &[SNAPSHOT], PS_OK),
            (
                "values apart",
                PS,
                &[
                    Append(BASELINE, &long),
                    Write("snapshot", "A=2\nB=it's\nLONG=y\n"),
                    SNAPSHOT,
                ],
                &["A: baseline='1' globals.ps1='2'", "B: baseline='a=b' globals.ps1=\"it's\"", &long_found],
            ),
            ("no baseline", PS, &[Gone(BASELINE), SNAPSHOT], &["cannot run: <root>/usr/share/mios/reference/env-baseline.txt: No such file*"]),
            ("no list of known drift", PS, &[Gone(KNOWN), SNAPSHOT], &["cannot run: <root>/usr/share/mios/reference/ps-env-parity-known-drift.txt: No such file*"]),
            ("no snapshot", PS, &[], &["cannot run: no environment snapshot was given"]),
            (
                "sound workspaces",
                RUST,
                &[Write("one/Cargo.toml", ""), Write("two/Cargo.toml", ""), Args(&["true"])],
                &["clean: Rust quality gate green: one two"],
            ),
            (
                "a crate cargo faults three times, and no second workspace",
                RUST,
                &[
                    Write("one/Cargo.toml", PACKAGE),
                    Write("one/src/lib.rs", "pub fn a(x: Option<u8>) -> u8 {\n  x.unwrap()\n}\n#[test]\nfn b() {\n    panic!()\n}\n"),
                ],
                &[
                    "one is not rustfmt-clean -- run: cd one && cargo fmt --all\nDiff in*",
                    "one clippy -D warnings failed\nerror: used `unwrap()`*",
                    "one cargo test failed\nfailures:\n*",
                    "two/Cargo.toml is missing",
                ],
            ),
            (
                "a lint denied elsewhere, and a crate left out",
                RUST,
                &[
                    Swap(SSOT, "\"one\", \"two\"", "\"two\""),
                    Write("two/Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"left-out\"]\n"),
                    Write("two/a/Cargo.toml", PACKAGE),
                    Write("two/a/src/lib.rs", "pub fn a(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n"),
                    Write("two/left-out/Cargo.toml", "[package]\nname = \"left-out\"\nversion = \"0.1.0\"\n"),
                    Write("two/left-out/src/lib.rs", "nonsense!();\n"),
                ],
                &["clean: Rust quality gate green: two"],
            ),
            (
                "no cargo",
                RUST,
                &[Swap(SSOT, "\"one\", \"two\"", "\"one\""), Write("one/Cargo.toml", ""), Args(&["<root>/none"])],
                &["one is not rustfmt-clean*", "one clippy -D warnings failed", "one cargo test failed"],
            ),
            (
                "no workspaces",
                RUST,
                &[Swap(SSOT, "\"one\", \"two\"", "")],
                &["[drift.rust_quality].workspaces is empty in mios.toml"],
            ),
            (
                "settings of another kind",
                RUST,
                &[Swap(SSOT, "[\"clippy::unwrap_used\"]", "true")],
                &["cannot run: [drift.rust_quality] unreadable in mios.toml: usr/share/mios/mios.toml: drift.rust_quality.deny_lints is not a list"],
            ),
            (
                "no mios.toml",
                RUST,
                &[Gone(SSOT)],
                &["cannot run: [drift.rust_quality] unreadable in mios.toml: <root>/usr/share/mios/mios.toml: No such file*"],
            ),
            ("units the image has, and accepted complaints", UNITS, &[REPORT], UNITS_OK),
            (
                "other complaints",
                UNITS,
                &[Append("report", "Unit p.service not found.\n  a:1: Unknown key\n"), REPORT],
                &["Unit p.service not found.", "  a:1: Unknown key"],
            ),
            (
                "a pattern that is none",
                UNITS,
                &[Swap(SSOT, "is not executable", "("), REPORT],
                &["cannot run: regex parse error*"],
            ),
            ("no report", UNITS, &[Gone("report"), REPORT], &["cannot run: <root>/report: No such file*"]),
            ("no mios.toml", UNITS, &[Gone(SSOT), REPORT], &[NO_TOML]),
            ("a program with its source", EXES, &[], &["clean: All tracked Windows .exe binaries have verifiable source provenance"]),
            (
                "a program without, and one declared",
                EXES,
                &[
                    Write("usr/share/mios/windows/new.exe", ""),
                    Write("usr/share/mios/windows/old.exe", ""),
                ],
                &[
                    "NOTE: old.exe has no in-repo source (declared in [security.windows_binaries].source_exempt)",
                    "Tracked Windows binary new.exe lacks reproducible source build (ADR-0003 violation)",
                ],
            ),
            (
                "nothing is declared without mios.toml",
                EXES,
                &[Write("usr/share/mios/windows/old.exe", ""), Gone(SSOT)],
                &["Tracked Windows binary old.exe lacks reproducible source build (ADR-0003 violation)"],
            ),
            (
                "a tree without programs",
                EXES,
                &[Without("usr/share/mios/windows")],
                &["clean: skipped: this tree has no usr/share/mios/windows"],
            ),
            (
                "the programs deleted",
                EXES,
                &[Gone("usr/share/mios/windows")],
                &["cannot run: usr/share/mios/windows is tracked but missing*"],
            ),
            ("too few files", SLUG, &[], &["cannot run: scanned only 20 files -- the subject list is wrong"]),
            (
                "no org",
                SLUG,
                &[Swap(SSOT, "ghcr.io/acme-dev/app", "app")],
                &["cannot run: cannot read the org from [image].name"],
            ),
            (
                "no mios.toml",
                SLUG,
                &[Gone(SSOT)],
                &["cannot run: cannot read the org from [image].name: <root>/usr/share/mios/mios.toml: No such file*"],
            ),
        ];
        verify(CHECKS, TREE, rows);

        let base: Vec<_> = TREE
            .iter()
            .copied()
            .chain(many.iter().map(|f| (&**f, "")))
            .collect();
        let rows: &[Row] = &[
            ("spelt right", SLUG, &[], &[&slug_clean]),
            (
                "spelt wrong twice",
                SLUG,
                &[Untracked("a.txt", &wrong)],
                &slug_found,
            ),
            (
                "lines also right, or naming a document",
                SLUG,
                &[Write("a.txt", &mixed)],
                &[&slug_one],
            ),
            (
                "a document and a binary",
                SLUG,
                &[Write("a.md", &wrong), Write("a.bin", &binary)],
                &[&slug_one],
            ),
            (
                "generated files",
                SLUG,
                &[
                    Write("automation/manifest.json", &wrong),
                    Write("usr/share/doc/mios/knowledge/a", &wrong),
                ],
                &[&slug_two],
            ),
            (
                "a deleted file",
                SLUG,
                &[Write("a.txt", &wrong), Gone("a.txt")],
                &[&slug_one],
            ),
        ];
        verify(CHECKS, &base, rows);
    }
}
