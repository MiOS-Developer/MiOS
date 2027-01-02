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

/// The generator behind a name that `port/` answers to: its Python file while
/// that is still there, otherwise the module.
fn ported(root: &Path, dir: &str, name: &str) -> Option<String> {
    let python = format!("tools/{name}");
    let quoted = format!("\"{name}\"");
    let entries = std::fs::read_dir(root.join(dir).join("port")).ok()?;
    let module = entries.flatten().find(|e| {
        let text = std::fs::read_to_string(e.path()).unwrap_or_default();
        let code = text.split("#[cfg(test)]").next().unwrap_or_default();
        code.contains("const TOOLS") && code.contains(&quoted)
    })?;
    Some(match root.join(&python).exists() {
        true => python,
        false => format!("{dir}/port/{}", module.file_name().to_string_lossy()),
    })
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
            let args = call.get("args").and_then(|a| a.as_array());
            let args: Vec<&str> = args
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str())
                .collect();
            let sub = args.first().copied().unwrap_or("");
            calls += 1;
            let port = match table.contains_key(sub) {
                true => None,
                false => ported(root, dir, sub),
            };
            let compares = args.iter().any(|a| matches!(*a, "check" | "--check"));
            match table.get(sub) {
                None if port.is_some() => out.extend(port.filter(|_| !compares)),
                None => findings.push(format!(
                    "[generation.sync] step '{id}' calls `{tool} {sub}`, which {dispatch} does \
                     not dispatch -- the scope cannot see that step's generator"
                )),
                // A compare mode writes nothing, so the step projects nothing.
                Some(_) if compares => {}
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
        if !crate::port::support::tool_present(root, &root.join(gen)) {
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
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// `None`: a pattern this matcher cannot express, rejected rather than approximated.
    #[test]
    fn a_pattern_matches_one_star_in_its_own_directory() {
        const GEN: &str = "tools/generate-*.py";
        let rows = [
            ("a match", GEN, "tools/generate-ports.py", Some(true)),
            (
                "the star may be empty",
                GEN,
                "tools/generate-.py",
                Some(true),
            ),
            (
                "prefix and suffix may not overlap",
                GEN,
                "tools/generate-py",
                Some(false),
            ),
            (
                "nor share a character",
                "tools/ab*b.py",
                "tools/ab.py",
                Some(false),
            ),
            (
                "the same leaf elsewhere",
                GEN,
                "src/generate-ports.py",
                Some(false),
            ),
            (
                "one level deeper",
                GEN,
                "tools/sub/generate-ports.py",
                Some(false),
            ),
            ("two stars", "tools/*-*.py", "tools/a-b.py", None),
            (
                "a star in the directory",
                "tools/*/gen-*.py",
                "tools/a/gen-b.py",
                None,
            ),
            ("no star", "tools/generate.py", "tools/generate.py", None),
        ];
        let failed: Vec<_> = rows
            .iter()
            .filter(|(_, pattern, rel, want)| {
                split_pattern(pattern).is_some() != want.is_some()
                    || matches(pattern, rel) != want.unwrap_or(false)
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }

    const DISPATCH: &str = "enum Commands {\n    /// Render one.\n    RenderOne {\n        root: String,\n    },\n    #[command(name = \"two\")]\n    SecondThing,\n    Inline,\n}\nfn main() {\n    match c {\n        Commands::RenderOne { root } => one::run(&root),\n        Commands::SecondThing => { helper::load(); two_mod::run() }\n        Commands::Inline => println!(\"{}\", std::env::var(\"X\")),\n    }\n}\n";

    /// The scope is what the sync steps reach. `runtime_tool.rs` sits in the same
    /// directory and no step reaches it, and `std::` is not a sibling module.
    #[test]
    fn the_scope_is_the_modules_a_sync_step_reaches() {
        type Row<'a> = (
            &'a str,
            &'a [(&'a str, &'a str)],
            Result<&'a [&'a str], &'a str>,
            &'a [&'a str],
        );
        let rows: &[Row] = &[
            ("each step's modules, other tools ignored", &[("gen", "render-one"), ("other", "x"), ("gen", "two\", \"--root")],
                Ok(&["gen/src/helper.rs", "gen/src/one.rs", "gen/src/two_mod.rs"]), &[]),
            ("an arm with no module is the dispatcher itself", &[("gen", "inline")], Ok(&["gen/src/main.rs"]), &[]),
            ("a compare mode writes nothing", &[("gen", "render-one\", \"--check"), ("gen", "two\", \"check")], Ok(&[]), &[]),
            ("an undispatched compare mode is still a finding", &[("gen", "render-three\", \"--check")], Ok(&[]), &[
                "[generation.sync] step 's0' calls `gen render-three`, which gen/src/main.rs does not dispatch -- the scope cannot see that step's generator",
            ]),
            ("an undispatched subcommand is a finding, not a skip", &[("gen", "render-three")], Ok(&[]), &[
                "[generation.sync] step 's0' calls `gen render-three`, which gen/src/main.rs does not dispatch -- the scope cannot see that step's generator",
            ]),
            ("a ported tool is its module, or the Python file that is still there", &[("gen", "new.py"), ("gen", "old.py"), ("gen", "new.py\", \"--check")],
                Ok(&["gen/src/port/ported.rs", "tools/old.py"]), &[]),
            ("a name only a test has is not dispatched", &[("gen", "test.py")], Ok(&[]), &[
                "[generation.sync] step 's0' calls `gen test.py`, which gen/src/main.rs does not dispatch -- the scope cannot see that step's generator",
            ]),
            ("no step for the tool", &[("other", "x")], Err("no [generation.sync] step calls `gen`"), &[]),
        ];
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("gen/src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("main.rs"), DISPATCH).unwrap();
        for m in ["one", "two_mod", "helper", "runtime_tool"] {
            std::fs::write(src.join(format!("{m}.rs")), "").unwrap();
        }
        std::fs::create_dir_all(src.join("port")).unwrap();
        std::fs::create_dir_all(tmp.path().join("tools")).unwrap();
        std::fs::write(tmp.path().join("tools/old.py"), "").unwrap();
        let port = "pub const TOOLS: &[Tool] = &[(\"new.py\", run), (\"old.py\", run)];\n#[cfg(test)]\n\"test.py\"\n";
        std::fs::write(src.join("port/ported.rs"), port).unwrap();
        let mut failed = Vec::new();
        for (name, calls, want, want_findings) in rows {
            let steps: String = calls
                .iter()
                .enumerate()
                .map(|(i, (tool, sub))| {
                    format!("[[generation.sync.steps]]\nid = \"s{i}\"\ncalls = [{{ tool = \"{tool}\", args = [\"{sub}\"] }}]\n")
                })
                .collect();
            let mut findings = Vec::new();
            let got = sync_generators(
                tmp.path(),
                &steps.parse().unwrap(),
                "gen",
                "gen/src/main.rs",
                &mut findings,
            );
            let good = match (&got, want) {
                (Ok(got), Ok(want)) => got.iter().eq(want.iter()),
                (Err(got), Err(want)) => got.contains(want),
                _ => false,
            };
            if !good || findings != *want_findings {
                failed.push(format!(
                    "{name}: want {want:?} {want_findings:?}, got {got:?} {findings:?}"
                ));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }

    /// A row's own compare mode: it runs, and what it says of the row is reported.
    #[test]
    fn a_row_is_compared_by_its_self_check() {
        const ROW: &str = "{ generator = \"g.py\", check = \"check_projection_self_checks\", output = \"out\", self_check = { script = \"cmp.py\", args = [\"{root}\"] } },\n";
        let unbuilt = ROW.replace("script = \"cmp.py\"", "tool = \"mios-gen\"");
        let empty =
            "{ generator = \"h\", check = \"check_projection_self_checks\", output = \"o\" },\n";
        let named = "row 'g.py::check_projection_self_checks'";
        type Row<'a> = (
            &'a str,
            String,
            &'a str,
            &'a str,
            Vec<String>,
            &'a [&'a str],
        );
        let rows: Vec<Row> = vec![
            ("a current output", ROW.into(), "want", "", vec![], &[]),
            ("a hand-edited output", ROW.into(), "hand edit", "", vec![format!("{named} (out) exit 1: out is stale")], &[]),
            ("a tool that was not resolved", unbuilt.clone(), "want", "", vec![format!("{named} could not run: tool 'mios-gen' is not built")], &["mios-gen"]),
            ("a tool resolved to nothing on disk", unbuilt.clone(), "want", "mios-gen=/nonexistent/mios-gen",
                vec![format!("{named} could not run: tool 'mios-gen' is not built")], &["mios-gen"]),
            ("a missing script", ROW.replace("cmp.py", "gone.py"), "want", "", vec![format!("{named} could not run: script 'gone.py' is not on disk")], &[]),
            ("a row that names this check with nothing to run", format!("{ROW}{empty}"), "want", "",
                vec!["row 'h::check_projection_self_checks' names check_projection_self_checks but carries no `self_check` -- nothing compares its output".into()], &[]),
            ("no self_check anywhere", empty.replace("check_projection_self_checks", "c"), "want", "",
                vec!["no registry row carries a `self_check` -- nothing was compared".into()], &[]),
            ("tools are listed sorted and once", ["z", "a", "z"].map(|t| unbuilt.replace("mios-gen", t)).concat(), "want", "",
                ["z", "a", "z"].map(|t| format!("{named} could not run: tool '{t}' is not built")).to_vec(), &["a", "z"]),
        ];
        let mut failed = Vec::new();
        for (name, surfaces, out, tools, want, listed) in &rows {
            let tmp = tempfile::tempdir().unwrap();
            let put = |rel: &str, text: &str| {
                std::fs::create_dir_all(tmp.path().join(rel).parent().unwrap()).unwrap();
                std::fs::write(tmp.path().join(rel), text).unwrap();
            };
            put(
                SSOT,
                &format!("[laws.projection_registry]\nsurfaces = [\n{surfaces}]\n"),
            );
            put("cmp.py", "import sys, os\nok = open(os.path.join(sys.argv[1], 'out')).read() == 'want'\n\
                print('current' if ok else 'out is stale', file=sys.stderr)\nsys.exit(0 if ok else 1)\n");
            put("out", out);
            let r = self_checks_with(tmp.path(), &tool_map(tools), Duration::from_secs(30));
            let got_tools = self_check_tools(tmp.path());
            let summary = !want.is_empty() || r.summary.starts_with("1 registry");
            if r.ok != want.is_empty()
                || r.could_not_run.is_some()
                || r.findings != *want
                || !summary
                || !got_tools.as_ref().is_ok_and(|t| t.iter().eq(listed.iter()))
            {
                failed.push(format!(
                    "{name}: want {want:?} {listed:?}, got {:?} {got_tools:?} {}",
                    r.findings, r.summary
                ));
            }
        }
        let map = tool_map("a=/p|b=/q|bad|=x|c=");
        if !map
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .eq([("a", "/p"), ("b", "/q")])
        {
            failed.push(format!("half a tool pair is dropped: got {map:?}"));
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
