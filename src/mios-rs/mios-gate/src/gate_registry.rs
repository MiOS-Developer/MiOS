// AI-hint: Verifies gate definitions, bounded main registrations and drift-tool references without mutating sources.
// AI-related: automation/98-drift-checks.sh, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs

use crate::Report;
use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;

const CHECK: &str = "gate-registry";

fn inspect(root: &Path) -> Result<Report, String> {
    let script = std::fs::read_to_string(root.join("automation/98-drift-checks.sh"))
        .map_err(|e| format!("cannot read automation/98-drift-checks.sh: {e}"))?;
    let definition = Regex::new(r"^(check_[a-z0-9_]+)\s*\(\)\s*\{").map_err(|e| e.to_string())?;
    let call = Regex::new(r"^[ \t]*(?:_run_check[ \t]+)?(check_[a-z0-9_]+)[ \t]*($|#|;|\|\||&&)")
        .map_err(|e| e.to_string())?;
    let function = Regex::new(r"^[a-zA-Z_][a-zA-Z0-9_]*\s*\(\)\s*\{").map_err(|e| e.to_string())?;
    let mut definitions = BTreeMap::<String, usize>::new();
    let mut calls = BTreeMap::<String, usize>::new();
    let mut in_main = false;
    let mut mains = 0;
    let mut closed = false;
    for line in script.lines() {
        let clean = line.split('#').next().unwrap_or("").trim_end();
        if clean == "main() {" {
            mains += 1;
            in_main = true;
            continue;
        }
        // This source contract uses column-zero function delimiters. Do not
        // count helper calls after main's closing delimiter as registrations.
        if in_main && clean == "}" {
            in_main = false;
            closed = true;
            continue;
        }
        if in_main && function.is_match(clean) {
            return Err("function definition encountered before main() closed".into());
        }
        if let Some(found) = definition.captures(line) {
            *definitions.entry(found[1].into()).or_default() += 1;
        }
        if in_main {
            if let Some(found) = call.captures(clean) {
                *calls.entry(found[1].into()).or_default() += 1;
            }
        }
    }
    if mains != 1 || !closed || in_main {
        return Err("expected one closed column-zero main() function".into());
    }
    if definitions.is_empty() || calls.is_empty() {
        return Err("gate definitions or main() registrations are empty".into());
    }
    let mut findings = Vec::new();
    for (name, count) in &definitions {
        if *count > 1 {
            findings.push(format!(
                "duplicate function definition: {name} ({count} times)"
            ));
        }
        match calls.get(name).copied().unwrap_or(0) {
            0 => findings.push(format!("defined check is not registered in main(): {name}")),
            1 => {}
            count => findings.push(format!(
                "duplicate registration, check called multiple times in main(): {name} ({count} times)"
            )),
        }
    }
    for name in calls.keys() {
        if !definitions.contains_key(name) {
            findings.push(format!("main() calls undefined check: {name}"));
        }
    }
    let tools = std::fs::read_dir(root.join("tools"))
        .map_err(|e| format!("cannot enumerate tools: {e}"))?;
    for entry in tools {
        let entry = entry.map_err(|e| format!("cannot read tools entry: {e}"))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "tools entry name is not UTF-8")?;
        if !name.starts_with("check-") || !name.ends_with(".py") || script.contains(&name) {
            continue;
        }
        let text = std::fs::read_to_string(entry.path())
            .map_err(|e| format!("cannot read tools/{name}: {e}"))?;
        let hint = text
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase();
        if hint.contains("drift check") || hint.contains("drift-check") {
            findings.push(format!("tools/{name} claims drift-check identity but is not referenced in 98-drift-checks.sh"));
        }
    }
    findings.sort();
    Ok(Report {
        check: CHECK.into(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{} gate definitions registered exactly once in main()",
            definitions.len()
        ),
        findings,
    })
}

pub fn check(root: &Path) -> Report {
    inspect(root).unwrap_or_else(|error| Report {
        check: CHECK.into(),
        ok: false,
        could_not_run: Some(error),
        summary: String::new(),
        findings: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const GATE: &str = "automation/98-drift-checks.sh";
    const TOOL: &str = "tools/check-fixture.py";
    const SOURCE: &str = "check_alpha() { :; }\nmain() {\n    _run_check check_alpha\n    check_beta || return 1\n}\ncheck_beta() { :; }\n_alias() {\n    check_alpha\n}\n";

    #[test]
    fn a_check_is_defined_and_registered_exactly_once() {
        type Want = Result<&'static [&'static str], &'static str>;
        const CLEAN: Want = Ok(&[]);
        const NO_MAIN: Want = Err("expected one closed column-zero main() function");
        const UNREFERENCED: Want = Ok(&["tools/check-fixture.py claims drift-check identity but is not referenced in 98-drift-checks.sh"]);
        let hint: &[u8] = b"# AI-hint: A drift check.\npass\n";
        let stub = "check_stub() { :; }\n";
        let in_main = |more: &str| SOURCE.replacen("main() {\n", &format!("main() {{\n{more}"), 1);
        let text = |s: String| Some(s.into_bytes());
        // The gate script and tools/check-fixture.py, each where the tree has it.
        type Row = (&'static str, Option<Vec<u8>>, Option<&'static [u8]>, Want);
        let rows: Vec<Row> = vec![
            ("a helper alias after main, and a late definition", text(SOURCE.into()), None, CLEAN),
            ("a definition twice", text(format!("{SOURCE}check_alpha() {{ :; }}\n")), None, Ok(&["duplicate function definition: check_alpha (2 times)"])),
            ("not registered", text(SOURCE.replace("    _run_check check_alpha\n", "")), None, Ok(&["defined check is not registered in main(): check_alpha"])),
            ("registered twice", text(in_main("    _run_check check_alpha\n")), None, Ok(&["duplicate registration, check called multiple times in main(): check_alpha (2 times)"])),
            ("a call to no check", text(in_main("    _run_check check_unknown\n")), None, Ok(&["main() calls undefined check: check_unknown"])),
            ("another check's second call does not hide a missing one", text(in_main("    check_alpha\n") + stub), None, Ok(&[
                "defined check is not registered in main(): check_stub",
                "duplicate registration, check called multiple times in main(): check_alpha (2 times)",
            ])),
            ("a comment is no registration", text(in_main("    # check_stub\n    : # _run_check check_stub\n") + stub), None, Ok(&["defined check is not registered in main(): check_stub"])),
            ("a new check that is registered", text(in_main("    check_stub\n") + stub), None, CLEAN),
            ("an empty script", text(String::new()), None, NO_MAIN),
            ("an empty main", text("main() {\n}\n".into()), None, Err("gate definitions or main() registrations are empty")),
            ("main not closed", text("check_alpha() { :; }\nmain() {\n check_alpha\n".into()), None, NO_MAIN),
            ("a function inside main", text("check_alpha() { :; }\nmain() {\n check_alpha\n_alias() {\n check_alpha\n}\n".into()), None, Err("function definition encountered before main() closed")),
            ("main twice", text("check_alpha() { :; }\nmain() {\n check_alpha\n}\nmain() {\n}\n".into()), None, NO_MAIN),
            ("a script that is no text", Some(vec![0xff]), None, Err("cannot read automation/98-drift-checks.sh: stream did not contain valid UTF-8")),
            ("no script", None, None, Err("cannot read automation/98-drift-checks.sh: No such file or directory (os error 2)")),
            ("a drift tool nothing names", text(SOURCE.into()), Some(hint), UNREFERENCED),
            ("a drift tool the script names", text(format!("# check-fixture.py\n{SOURCE}")), Some(hint), CLEAN),
            ("a tool that claims nothing", text(SOURCE.into()), Some(b"# A general tool\npass\n"), CLEAN),
            ("a tool that is no text", text(SOURCE.into()), Some(&[0xff]), Err("cannot read tools/check-fixture.py: stream did not contain valid UTF-8")),
            // An empty tool stands for a tree without the tools directory.
            ("no tools directory", text(SOURCE.into()), Some(b""), Err("cannot enumerate tools: No such file or directory (os error 2)")),
        ];
        let mut failed = Vec::new();
        for (name, script, tool, want) in rows {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            fs::create_dir(root.join("automation")).unwrap();
            if let Some(script) = &script {
                fs::write(root.join(GATE), script).unwrap();
            }
            if tool != Some(b"") {
                fs::create_dir(root.join("tools")).unwrap();
                fs::write(root.join(TOOL), tool.unwrap_or(b"pass\n")).unwrap();
            }
            let report = check(root);
            let code = match want {
                Ok([]) => 0,
                Ok(_) => 1,
                Err(_) => 2,
            };
            let got = match &report.could_not_run {
                Some(why) => Err(why.as_str()),
                None => Ok(report.findings.iter().map(String::as_str).collect()),
            };
            if (report.code(), &got) != (code, &want.map(<[_]>::to_vec)) {
                failed.push(format!(
                    "{name}: got {} {got:?}, want {code} {want:?}",
                    report.code()
                ));
            }
            let defined = String::from_utf8_lossy(script.as_deref().unwrap_or_default());
            let defined = defined.matches("() { :; }").count();
            let summary = format!("{defined} gate definitions registered exactly once in main()");
            if want == CLEAN && report.summary != summary {
                failed.push(format!("{name}: summary {:?}", report.summary));
            }
            if fs::read(root.join(GATE)).ok() != script {
                failed.push(format!("{name}: the check changed the script"));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}
