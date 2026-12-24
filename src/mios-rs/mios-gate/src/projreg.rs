// AI-hint: Asserts the Law 8 projection registry is complete in BOTH directions -- every generator the discovery globs find, and every module a [generation.sync] step dispatches to, is registered or itemised exempt, and every registered entry names a check that exists. Also runs each row's declared `self_check` (the generator's own compare mode) and names the row it fails.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, tools/drift-checks.py, usr/share/doc/mios/adr/0021-rust-static-binary-consolidation.md

use crate::Report;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CHECK: &str = "projection-coverage";
const SELF_CHECK: &str = "projection-self-checks";
/// The drift check a row names when its only comparison is its own `self_check`.
const SELF_CHECK_FN: &str = "check_projection_self_checks";
const SSOT: &str = "usr/share/mios/mios.toml";
const DRIFT: &str = "automation/98-drift-checks.sh";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// Split `dir/pre*suf` into (dir, pre, suf).
///
/// Deliberately a single-`*`, final-segment-only matcher rather than a glob
/// crate: the patterns this consumes are SSOT and a pattern this cannot
/// express must be REJECTED loudly, not silently matched by something more
/// permissive than its author meant.
fn split_pattern(pattern: &str) -> Option<(String, String, String)> {
    let (dir, leaf) = match pattern.rsplit_once('/') {
        Some((d, l)) => (d.to_string(), l),
        None => (String::new(), pattern),
    };
    if dir.contains('*') || leaf.matches('*').count() != 1 {
        return None;
    }
    let (pre, suf) = leaf.split_once('*')?;
    Some((dir, pre.to_string(), suf.to_string()))
}

fn matches(pattern: &str, rel: &str) -> bool {
    let Some((dir, pre, suf)) = split_pattern(pattern) else {
        return false;
    };
    let (rdir, rleaf) = match rel.rsplit_once('/') {
        Some((d, l)) => (d, l),
        None => ("", rel),
    };
    rdir == dir
        && rleaf.len() >= pre.len() + suf.len()
        && rleaf.starts_with(&pre)
        && rleaf.ends_with(&suf)
}

/// Every tracked file under `dir` whose name matches `pre*suf`, as repo-relative paths.
fn discover(root: &Path, pattern: &str) -> Result<Vec<String>, String> {
    let Some((dir, pre, suf)) = split_pattern(pattern) else {
        return Err(format!(
            "[laws.projection_registry].generator_globs entry {pattern:?} is not a \
             single-`*`, final-segment pattern -- this check cannot express it"
        ));
    };
    let abs = root.join(&dir);
    let Ok(entries) = std::fs::read_dir(&abs) else {
        return Err(format!("{} is not readable", abs.display()));
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !entry.path().is_file() {
            continue;
        }
        if name.len() >= pre.len() + suf.len() && name.starts_with(&pre) && name.ends_with(&suf) {
            out.push(if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            });
        }
    }
    Ok(out)
}

/// clap's default subcommand name for an enum variant: `RenderUsbStorage` -> `render-usb-storage`.
fn kebab(variant: &str) -> String {
    let mut out = String::new();
    for (i, c) in variant.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// Subcommand name -> the sibling modules its dispatch arms call, read from the
/// text of a clap dispatcher (`enum Commands` plus `Commands::Variant` arms).
///
/// This is what makes "generator" a fact and not a filename pattern: a module
/// is a projector when a `[generation.sync]` step reaches it through here. An
/// arm that calls no sibling module does its work in the dispatcher itself,
/// and maps to the empty set.
fn dispatch_modules(text: &str, modules: &BTreeSet<String>) -> BTreeMap<String, BTreeSet<String>> {
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    let mut pending: Option<String> = None;
    let mut in_enum = false;
    for line in text.lines() {
        if !in_enum {
            in_enum = line.contains("enum Commands");
            continue;
        }
        if line.starts_with('}') {
            break;
        }
        // Variants and their attributes sit at exactly one indent level;
        // anything deeper is a field of the variant above.
        let Some(body) = line.strip_prefix("    ") else {
            continue;
        };
        if body.starts_with(' ') {
            continue;
        }
        if body.starts_with("#[command(") {
            if let Some((_, rest)) = body.split_once("name = \"") {
                pending = rest.split('"').next().map(str::to_string);
            }
            continue;
        }
        let ident: String = body
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if ident.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            let name = pending.take().unwrap_or_else(|| kebab(&ident));
            names.insert(ident, name);
        }
    }

    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut arms = text.split("Commands::");
    arms.next();
    for arm in arms {
        let variant: String = arm
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        let Some(name) = names.get(&variant) else {
            continue;
        };
        let called = out.entry(name.clone()).or_default();
        for (i, _) in arm.match_indices("::") {
            let head = &arm[..i];
            let start = head
                .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .map_or(0, |p| p + 1);
            if modules.contains(&head[start..]) {
                called.insert(head[start..].to_string());
            }
        }
    }
    out
}

/// The generators `[generation.sync]` reaches through one tool's dispatcher.
///
/// A step that calls a subcommand the dispatcher does not have is a finding,
/// never a skip: the scope could not see that step's generator.
fn sync_generators(
    root: &Path,
    ssot: &toml::Value,
    tool: &str,
    dispatch: &str,
    findings: &mut Vec<String>,
) -> Result<BTreeSet<String>, String> {
    let Ok(text) = std::fs::read_to_string(root.join(dispatch)) else {
        return Err(format!(
            "[laws.projection_registry].sync_dispatch {dispatch} could not be read"
        ));
    };
    let dir = dispatch.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
        return Err(format!("{dir} is not readable"));
    };
    let modules: BTreeSet<String> = entries
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_string_lossy()
                .strip_suffix(".rs")
                .map(str::to_string)
        })
        .collect();
    let table = dispatch_modules(&text, &modules);

    let steps = ssot
        .get("generation")
        .and_then(|g| g.get("sync"))
        .and_then(|s| s.get("steps"))
        .and_then(|s| s.as_array());
    let mut out = BTreeSet::new();
    let mut calls = 0;
    for step in steps.into_iter().flatten() {
        let id = str_field(step, "id");
        let step_calls = step.get("calls").and_then(|c| c.as_array());
        for call in step_calls.into_iter().flatten() {
            if str_field(call, "tool") != tool {
                continue;
            }
            let sub = call
                .get("args")
                .and_then(|a| a.as_array())
                .and_then(|a| a.first())
                .and_then(|a| a.as_str())
                .unwrap_or("");
            calls += 1;
            match table.get(sub) {
                None => findings.push(format!(
                    "[generation.sync] step '{id}' calls `{tool} {sub}`, which {dispatch} does \
                     not dispatch -- the scope cannot see that step's generator"
                )),
                Some(called) if called.is_empty() => {
                    out.insert(dispatch.to_string());
                }
                Some(called) => out.extend(called.iter().map(|m| format!("{dir}/{m}.rs"))),
            }
        }
    }
    if calls == 0 {
        return Err(format!(
            "no [generation.sync] step calls `{tool}` -- an empty projector scope is a \
             broken scope, not a clean tree"
        ));
    }
    Ok(out)
}

fn str_field<'a>(entry: &'a toml::Value, key: &str) -> &'a str {
    entry.get(key).and_then(|v| v.as_str()).unwrap_or("").trim()
}

pub fn check(root: &Path) -> Report {
    let ssot = root.join(SSOT);
    let drift = root.join(DRIFT);
    let Ok(ssot_text) = std::fs::read_to_string(&ssot) else {
        return cannot_run(format!("{SSOT} could not be read"));
    };
    let Ok(ssot_val) = ssot_text.parse::<toml::Value>() else {
        return cannot_run(format!("{SSOT} did not parse"));
    };
    // The drift script is the register's other half. Unreadable is cannot-run,
    // never a pass: a missing file would make every `check = ...` unverifiable.
    let Ok(drift_text) = std::fs::read_to_string(&drift) else {
        return cannot_run(format!("{DRIFT} could not be read"));
    };

    let Some(reg) = ssot_val
        .get("laws")
        .and_then(|l| l.get("projection_registry"))
        .and_then(|r| r.as_table())
    else {
        return cannot_run("mios.toml declares no [laws.projection_registry] table");
    };

    let surfaces = match reg.get("surfaces").and_then(|v| v.as_array()) {
        Some(a) if !a.is_empty() => a,
        _ => return cannot_run("[laws.projection_registry].surfaces is absent or empty"),
    };
    let globs: Vec<String> = match reg.get("generator_globs").and_then(|v| v.as_array()) {
        Some(a) if !a.is_empty() => a
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect(),
        _ => {
            return cannot_run(
                "[laws.projection_registry].generator_globs is absent or empty -- \
                 this check's scope is SSOT, and an unscoped run would pass on the empty set",
            )
        }
    };
    // Absent `exempt` is the empty register, which is the desired state; absent
    // `max_exempt` is NOT, because then the ceiling could never be ratcheted.
    let empty = Vec::new();
    let exempt_rows = reg
        .get("exempt")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty);
    let Some(max_exempt) = reg.get("max_exempt").and_then(|v| v.as_integer()) else {
        return cannot_run(
            "[laws.projection_registry].max_exempt is absent or not an integer -- \
             an unbounded exemption list is not a shrink-only register",
        );
    };

    let mut findings = Vec::new();

    // --- discover the generators in scope -----------------------------------
    let mut discovered: BTreeSet<String> = BTreeSet::new();
    for g in &globs {
        match discover(root, g) {
            Ok(hits) => discovered.extend(hits),
            Err(why) => return cannot_run(why),
        }
    }
    if discovered.is_empty() {
        return cannot_run(format!(
            "the {} discovery glob(s) matched no file -- an empty scope is a broken \
             glob, not a clean tree",
            globs.len()
        ));
    }

    // The crate that holds the sync projectors also holds runtime tools and
    // libraries, so a filename glob over it calls all of them generators. Its
    // scope is read from fact instead: the modules a sync step dispatches to.
    let (Some(sync_tool), Some(sync_dispatch)) = (
        reg.get("sync_tool").and_then(|v| v.as_str()),
        reg.get("sync_dispatch").and_then(|v| v.as_str()),
    ) else {
        return cannot_run(
            "[laws.projection_registry].sync_tool / .sync_dispatch are absent -- without \
             them no [generation.sync] projector is in scope",
        );
    };
    match sync_generators(root, &ssot_val, sync_tool, sync_dispatch, &mut findings) {
        Ok(hits) => discovered.extend(hits),
        Err(why) => return cannot_run(why),
    }

    // --- read the register --------------------------------------------------
    let mut registered: BTreeSet<String> = BTreeSet::new();
    for (i, s) in surfaces.iter().enumerate() {
        let gen = str_field(s, "generator");
        let chk = str_field(s, "check");
        let out = str_field(s, "output");
        if gen.is_empty() {
            findings.push(format!(
                "[laws.projection_registry].surfaces[{i}] has no `generator`"
            ));
            continue;
        }
        // One generator can legitimately appear on several rows (one per
        // projected surface), so a repeat is not itself a finding.
        registered.insert(gen.to_string());
        if !root.join(gen).exists() {
            findings.push(format!("registered generator '{gen}' is not on disk"));
        }
        if chk.is_empty() {
            findings.push(format!("registered generator '{gen}' names no `check`"));
        } else if !drift_text.contains(&format!("\n{chk}()"))
            && !drift_text.contains(&format!("\n{chk} ()"))
        {
            findings.push(format!(
                "registered generator '{gen}' names check '{chk}', which is not \
                 defined in {DRIFT}"
            ));
        }
        // Law 8 is regenerate-and-DIFF: a row that does not say what it
        // projects cannot be diffed against anything.
        if out.is_empty() {
            findings.push(format!(
                "registered generator '{gen}' (check '{chk}') declares no `output` -- \
                 a registry row that does not name the projected surface cannot be verified"
            ));
        }
    }

    let mut exempted: BTreeSet<String> = BTreeSet::new();
    for (i, e) in exempt_rows.iter().enumerate() {
        let gen = str_field(e, "generator");
        let reason = str_field(e, "reason");
        if gen.is_empty() {
            findings.push(format!(
                "[laws.projection_registry].exempt[{i}] has no `generator`"
            ));
            continue;
        }
        if reason.is_empty() {
            findings.push(format!(
                "exempt generator '{gen}' carries no `reason` -- a bare name is a \
                 count, not an itemised register"
            ));
        }
        if registered.contains(gen) {
            findings.push(format!(
                "generator '{gen}' is both registered and exempt -- the exemption \
                 would hide a change to the registered row"
            ));
        }
        exempted.insert(gen.to_string());
    }
    if exempt_rows.len() as i64 > max_exempt {
        findings.push(format!(
            "{} exempt generator(s) against a ceiling of {max_exempt} -- the register \
             is shrink-only; close the gap instead of raising it",
            exempt_rows.len()
        ));
    }

    // --- anchor the glob against the register -------------------------------
    // The coverage assertion below is only as wide as `discovered`, so the
    // globs are the check's own allowlist and must be anchored to something
    // outside themselves -- otherwise DELETING a glob shrinks the scope and
    // the check reports clean over what is left. (That is not hypothetical:
    // dropping "tools/render-*.py" took the scope from 21 to 17 and still
    // exited 0, until this block.) The anchor is the register itself: any
    // directory a glob names is IN scope, so every registry row living in one
    // of those directories must be matched by some glob.
    let glob_dirs: BTreeSet<String> = globs
        .iter()
        .filter_map(|g| split_pattern(g).map(|(d, _, _)| d))
        .collect();
    for name in registered.iter().chain(exempted.iter()) {
        let parent = name.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        let covered = globs.iter().any(|g| matches(g, name));
        if glob_dirs.contains(parent) && !covered {
            findings.push(format!(
                "'{name}' is on the registry and sits in a directory the discovery \
                 globs claim, but no glob matches it -- the scope has narrowed and \
                 the coverage assertion no longer sees this generator"
            ));
        }
        if covered && !discovered.contains(name) {
            findings.push(format!(
                "'{name}' is on the registry and matches a discovery glob, but the \
                 glob did not find it -- the discovery scope is broken"
            ));
        }
    }

    // --- the reverse assertion this check exists for ------------------------
    for gen in &discovered {
        if !registered.contains(gen) && !exempted.contains(gen) {
            findings.push(format!(
                "generator '{gen}' writes into the tree but is on neither \
                 [laws.projection_registry].surfaces nor .exempt -- Law 8 needs a \
                 check for it, or an itemised exemption saying why it needs none"
            ));
        }
    }

    let ok = findings.is_empty();
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary: format!(
            "{} generator(s) in scope, {} registry row(s) over {} generator(s), \
             {} exempt (ceiling {max_exempt})",
            discovered.len(),
            surfaces.len(),
            registered.len(),
            exempt_rows.len()
        ),
        findings,
    }
}

// --- self-checks: each row's own compare mode -------------------------------

/// The registry rows, or why they could not be read.
fn registry_rows(root: &Path) -> Result<Vec<toml::Value>, String> {
    let text = std::fs::read_to_string(root.join(SSOT))
        .map_err(|_| format!("{SSOT} could not be read"))?;
    let val = text
        .parse::<toml::Value>()
        .map_err(|_| format!("{SSOT} did not parse"))?;
    match val
        .get("laws")
        .and_then(|l| l.get("projection_registry"))
        .and_then(|r| r.get("surfaces"))
        .and_then(|s| s.as_array())
    {
        Some(a) if !a.is_empty() => Ok(a.clone()),
        _ => Err("[laws.projection_registry].surfaces is absent or empty".to_string()),
    }
}

/// Every native tool a row's `self_check` names, sorted and unique: the drift
/// script resolves each one to a built binary (MIOS_PROJECTION_TOOLS).
pub fn self_check_tools(root: &Path) -> Result<Vec<String>, String> {
    let rows = registry_rows(root)?;
    let tools: BTreeSet<String> = rows
        .iter()
        .filter_map(|s| s.get("self_check"))
        .map(|c| str_field(c, "tool").to_string())
        .filter(|t| !t.is_empty())
        .collect();
    Ok(tools.into_iter().collect())
}

/// `name=/path|name=/path` as the drift script resolved them.
fn tool_map(spec: &str) -> BTreeMap<String, String> {
    spec.split('|')
        .filter_map(|e| e.split_once('='))
        .filter(|(n, p)| !n.is_empty() && !p.is_empty())
        .map(|(n, p)| (n.to_string(), p.to_string()))
        .collect()
}

/// Run one [generation.sync]-shaped call with `{root}` = `root`.
/// Ok((exit code, last output line)); Err(why it could not run).
fn run_call(
    root: &Path,
    call: &toml::Value,
    tools: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<(i32, String), String> {
    let at = root.to_string_lossy().to_string();
    let args: Vec<String> = call
        .get("args")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str())
        .map(|a| a.replace("{root}", &at))
        .collect();
    let script = str_field(call, "script");
    let tool = str_field(call, "tool");
    let mut cmd = if !script.is_empty() {
        if !root.join(script).is_file() {
            return Err(format!("script '{script}' is not on disk"));
        }
        let mut c = Command::new("python3");
        c.arg(root.join(script));
        c
    } else if !tool.is_empty() {
        match tools.get(tool) {
            Some(p) if Path::new(p).is_file() => Command::new(p),
            _ => return Err(format!("tool '{tool}' is not built")),
        }
    } else {
        return Err("the call names neither `tool` nor `script`".to_string());
    };
    let mut child = cmd
        .args(&args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("could not wait: {e}")),
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("could not read output: {e}"))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let text = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    let last = text.trim().lines().last().unwrap_or("").to_string();
    Ok((out.status.code().unwrap_or(-1), last))
}

/// Run every registry row's `self_check` and name the row it fails. A tool
/// that is not built is could-not-run for that row and a finding, never a pass.
pub fn self_checks(root: &Path) -> Report {
    let spec = std::env::var("MIOS_PROJECTION_TOOLS").unwrap_or_default();
    self_checks_with(root, &tool_map(&spec), Duration::from_secs(300))
}

fn self_checks_with(root: &Path, tools: &BTreeMap<String, String>, timeout: Duration) -> Report {
    let rows = match registry_rows(root) {
        Ok(r) => r,
        Err(why) => {
            let mut r = cannot_run(why);
            r.check = SELF_CHECK.to_string();
            return r;
        }
    };
    let mut findings = Vec::new();
    let mut ran = 0;
    for s in &rows {
        let key = format!("{}::{}", str_field(s, "generator"), str_field(s, "check"));
        let Some(call) = s.get("self_check") else {
            if str_field(s, "check") == SELF_CHECK_FN {
                findings.push(format!(
                    "row '{key}' names {SELF_CHECK_FN} but carries no `self_check` -- \
                     nothing compares its output"
                ));
            }
            continue;
        };
        ran += 1;
        match run_call(root, call, tools, timeout) {
            Err(why) => findings.push(format!("row '{key}' could not run: {why}")),
            Ok((0, _)) => {}
            Ok((rc, last)) => findings.push(format!(
                "row '{key}' ({}) exit {rc}: {last}",
                str_field(s, "output")
            )),
        }
    }
    if ran == 0 {
        findings.push("no registry row carries a `self_check` -- nothing was compared".to_string());
    }
    Report {
        check: SELF_CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!("{ran} registry self-check(s) equal their generator's rendering"),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_pattern_rejects_what_it_cannot_express() {
        assert!(split_pattern("tools/generate-*.py").is_some());
        // Two stars, a star in a directory component, and no star at all are
        // all rejected rather than approximated.
        assert!(split_pattern("tools/*-*.py").is_none());
        assert!(split_pattern("tools/*/gen-*.py").is_none());
        assert!(split_pattern("tools/generate.py").is_none());
    }

    #[test]
    fn test_matches_is_anchored_to_the_directory() {
        assert!(matches("tools/generate-*.py", "tools/generate-ports.py"));
        // Same leaf, different directory: not a match.
        assert!(!matches("tools/generate-*.py", "src/generate-ports.py"));
        // Nested one level deeper: not a match either.
        assert!(!matches(
            "tools/generate-*.py",
            "tools/sub/generate-ports.py"
        ));
    }

    #[test]
    fn test_matches_does_not_let_prefix_and_suffix_overlap() {
        // `generate-*.py` must not match the bare stem `generate-.py`'s
        // shorter cousin `generate-py`, nor let `*` consume the suffix.
        assert!(!matches("tools/generate-*.py", "tools/generate-py"));
        assert!(matches("tools/generate-*.py", "tools/generate-.py"));
    }

    const DISPATCH: &str = "enum Commands {\n    /// Render one.\n    RenderOne {\n        root: String,\n    },\n    #[command(name = \"two\")]\n    SecondThing,\n    Inline,\n}\nfn main() {\n    match c {\n        Commands::RenderOne { root } => one::run(&root),\n        Commands::SecondThing => { helper::load(); two_mod::run() }\n        Commands::Inline => println!(\"{}\", std::env::var(\"X\")),\n    }\n}\n";

    fn tree(steps: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("gen/src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("main.rs"), DISPATCH).unwrap();
        for m in ["one", "two_mod", "helper", "runtime_tool"] {
            std::fs::write(src.join(format!("{m}.rs")), "").unwrap();
        }
        std::fs::write(tmp.path().join("ssot.toml"), steps).unwrap();
        tmp
    }

    fn reach(steps: &str) -> (Result<BTreeSet<String>, String>, Vec<String>) {
        let tmp = tree(steps);
        let ssot: toml::Value = steps.parse().unwrap();
        let mut findings = Vec::new();
        let got = sync_generators(tmp.path(), &ssot, "gen", "gen/src/main.rs", &mut findings);
        (got, findings)
    }

    #[test]
    fn test_scope_is_the_modules_a_sync_step_reaches() {
        let (got, findings) = reach(
            "[[generation.sync.steps]]\nid = \"a\"\ncalls = [{ tool = \"gen\", args = [\"render-one\"] }, { tool = \"other\", args = [\"x\"] }]\n\
             [[generation.sync.steps]]\nid = \"b\"\ncalls = [{ tool = \"gen\", args = [\"two\", \"--root\"] }]\n",
        );
        let got: Vec<String> = got.unwrap().into_iter().collect();
        // `runtime_tool.rs` sits in the same directory and no step reaches it:
        // it is not a generator. `std::` is not a sibling module.
        assert_eq!(
            got,
            ["gen/src/helper.rs", "gen/src/one.rs", "gen/src/two_mod.rs"]
        );
        assert!(findings.is_empty());
    }

    #[test]
    fn test_an_arm_with_no_module_is_the_dispatcher_itself() {
        let (got, _) = reach(
            "[[generation.sync.steps]]\nid = \"a\"\ncalls = [{ tool = \"gen\", args = [\"inline\"] }]\n",
        );
        assert_eq!(
            got.unwrap().into_iter().collect::<Vec<_>>(),
            ["gen/src/main.rs"]
        );
    }

    #[test]
    fn test_an_undispatched_subcommand_is_a_finding_not_a_skip() {
        let (got, findings) = reach(
            "[[generation.sync.steps]]\nid = \"gone\"\ncalls = [{ tool = \"gen\", args = [\"render-three\"] }]\n",
        );
        assert!(got.unwrap().is_empty());
        assert!(findings[0].contains("step 'gone' calls `gen render-three`"));
    }

    #[test]
    fn test_no_step_for_the_tool_cannot_run() {
        let (got, _) = reach(
            "[[generation.sync.steps]]\nid = \"a\"\ncalls = [{ tool = \"other\", args = [\"x\"] }]\n",
        );
        assert!(got.unwrap_err().contains("no [generation.sync] step calls"));
    }

    fn self_tree(rows: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let ssot = tmp.path().join(SSOT);
        std::fs::create_dir_all(ssot.parent().unwrap()).unwrap();
        std::fs::write(
            &ssot,
            format!("[laws.projection_registry]\nsurfaces = [\n{rows}\n]\n"),
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("cmp.py"),
            "import sys, os\nok = open(os.path.join(sys.argv[1], 'out')).read() == 'want'\n\
             print('current' if ok else 'out is stale', file=sys.stderr)\nsys.exit(0 if ok else 1)\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("out"), "want").unwrap();
        tmp
    }

    const ROW: &str = "{ generator = \"g.py\", check = \"check_projection_self_checks\", output = \"out\", self_check = { script = \"cmp.py\", args = [\"{root}\"] } },";

    fn run(tmp: &tempfile::TempDir, tools: &[(&str, &str)]) -> Report {
        let map = tools
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        self_checks_with(tmp.path(), &map, Duration::from_secs(30))
    }

    #[test]
    fn test_self_check_passes_on_a_current_output() {
        let tmp = self_tree(ROW);
        let r = run(&tmp, &[]);
        assert!(r.ok, "{:?}", r.findings);
        assert!(r.summary.starts_with("1 registry"));
    }

    #[test]
    fn test_self_check_names_the_row_of_a_hand_edited_output() {
        let tmp = self_tree(ROW);
        std::fs::write(tmp.path().join("out"), "hand edit").unwrap();
        let r = run(&tmp, &[]);
        assert!(!r.ok);
        assert!(r.findings[0]
            .contains("row 'g.py::check_projection_self_checks' (out) exit 1: out is stale"));
    }

    #[test]
    fn test_an_unbuilt_tool_is_a_finding_never_a_pass() {
        let tmp = self_tree("{ generator = \"g\", check = \"c\", output = \"o\", self_check = { tool = \"mios-gen\", args = [] } },");
        let r = run(&tmp, &[]);
        assert!(r.findings[0].contains("could not run: tool 'mios-gen' is not built"));
        let r = run(&tmp, &[("mios-gen", "/nonexistent/mios-gen")]);
        assert!(r.findings[0].contains("is not built"));
    }

    #[test]
    fn test_a_row_naming_this_check_with_nothing_to_run_is_a_finding() {
        let tmp = self_tree(&format!("{ROW}\n{{ generator = \"h\", check = \"check_projection_self_checks\", output = \"o\" }},"));
        let r = run(&tmp, &[]);
        assert!(!r.ok);
        assert!(r.findings.iter().any(|f| f.contains("row 'h::check_projection_self_checks' names check_projection_self_checks but carries no `self_check`")));
    }

    #[test]
    fn test_no_self_check_anywhere_is_not_a_clean_tree() {
        let tmp = self_tree("{ generator = \"g\", check = \"c\", output = \"o\" },");
        let r = run(&tmp, &[]);
        assert!(r.findings[0].contains("nothing was compared"));
    }

    #[test]
    fn test_tool_map_and_tool_list() {
        let m = tool_map("a=/p|b=/q|bad|=x|c=");
        assert_eq!(m.len(), 2);
        assert_eq!(m["b"], "/q");
        let tmp = self_tree(&format!("{ROW}\n{{ generator = \"g\", check = \"c\", output = \"o\", self_check = {{ tool = \"z\" }} }},\n{{ generator = \"g\", check = \"c\", output = \"o\", self_check = {{ tool = \"a\" }} }},"));
        assert_eq!(self_check_tools(tmp.path()).unwrap(), ["a", "z"]);
    }
}
