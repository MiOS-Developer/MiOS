// AI-hint: Checks that keep the gate itself honest: negative tests that prove red and green, no pipefail-hidden greps, declared test skips, and templates whose scaffolds conform.
// AI-related: tests/drift-gate-negatives.sh, usr/libexec/mios/mios-new, usr/libexec/mios/check-template-conformance
use super::support::{at, present, repr, repr_str, ssot, strings, text_lossy, under, Check, SSOT};
use regex::Regex;
use std::path::Path;
use std::process::Command;

pub const CHECKS: &[super::Named] = &[
    ("negatives-are-effective", |c| {
        negatives_are_effective(&c.root).unwrap_or_else(Check::cannot_run)
    }),
    ("pipefail-grep-lint", |c| {
        pipefail_grep_lint(&c.root).unwrap_or_else(Check::cannot_run)
    }),
    ("skip-list-covered", |c| {
        skip_list_covered(&c.root).unwrap_or_else(Check::cannot_run)
    }),
    ("template-self-conformance", |c| {
        template_self_conformance(&c.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const NEGATIVES: &str = "tests/drift-gate-negatives.sh";
const TEMPLATES: &str = "usr/share/mios/templates";
/// Fewer template files than this means the corpus was emptied, not graded.
const MIN_TEMPLATES: usize = 20;

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// The negative harness without undecodable bytes; None when this tree never had it.
fn negatives(root: &Path) -> Result<Option<String>, String> {
    let path = root.join(NEGATIVES);
    if !present(root, &path)? {
        return Ok(None);
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text: String = bytes.utf8_chunks().map(|c| c.valid()).collect();
    Ok(Some(text.replace("\r\n", "\n").replace('\r', "\n")))
}

fn no_harness() -> Check {
    Check::pass(format!(
        "SKIP: {NEGATIVES} is not part of this tree; nothing was examined"
    ))
}

fn negatives_are_effective(root: &Path) -> Result<Check, String> {
    let Some(content) = negatives(root)? else {
        return Ok(no_harness());
    };
    let test_fn = regex(r"(?m)^(test_[a-zA-Z0-9_]+)\(\)\s*\{")?;
    let any_fn = regex(r"(?ms)^([a-zA-Z_][a-zA-Z0-9_]*)\(\)\s*[{(][ \t]*\n(.*?)^[})]")?;
    let main_fn = regex(r"(?m)^\s*main\(\)\s*\{")?;
    let comment = regex(r"(?m)#.*$")?;
    let logged = regex(r#"\b(log|echo)\s+("[^"]*"|'[^']*')"#)?;
    let gate_call = regex(
        r"98-drift-checks\.sh|97-ssot-lint|\b_neg_gate\b|\bcheck_[a-zA-Z0-9_]+|\b_[a-zA-Z0-9_]+_(?:run|cmd|fail)\b|tools/|usr/libexec/",
    )?;
    let invocation = regex(
        r"98-drift-checks\.sh|97-ssot-lint\.sh|tools/|automation/|usr/libexec/|usr/lib/mios/|check_[a-zA-Z0-9_]+|\b_[a-zA-Z0-9_]+_run\b|\b_[a-zA-Z0-9_]+_cmd\b|\b_[a-zA-Z0-9_]+_fail\b|\b_neg_gate\b",
    )?;
    let helper_asserts = regex(r"\b(die|return\s+[1-9]|FAIL)\b")?;
    let test_asserts = regex(r"\b(die|exit\s+[1-9]|return\s+[1-9]|FAIL)\b")?;
    // Lines naming a gate, so `_neg_gate check_x` is one call, not two.
    let sites = |text: &str| text.lines().filter(|l| gate_call.is_match(l)).count();

    // Without a readable SSOT nothing is exempt, which only makes the check stricter.
    let single_phase = ssot(root)
        .map(|s| strings(&s, "drift.negatives_effective.single_phase"))
        .unwrap_or_default();

    // Harness functions that prove both directions themselves, for the tests that call them.
    let mut helpers = Vec::new();
    let mut from = 0;
    while let Some(found) = any_fn.captures_at(&content, from) {
        let (whole, name, body) = (found.get_match(), &found[1], &found[2]);
        if name.starts_with("test_") {
            // Only its first line is passed over: a function defined inside a test counts.
            from = whole.start() + 1;
            continue;
        }
        from = whole.end();
        let body = comment.replace_all(body, "");
        if sites(&body) >= 2 && helper_asserts.is_match(&body) {
            helpers.push(name.to_owned());
        }
    }

    let tests: Vec<_> = test_fn.captures_iter(&content).collect();
    let mut findings = Vec::new();
    for (i, test) in tests.iter().enumerate() {
        let name = &test[1];
        let end = tests
            .get(i + 1)
            .map_or(content.len(), |next| next.get_match().start());
        let body = &content[test.get_match().start()..end];
        let body = main_fn.find(body).map_or(body, |m| &body[..m.start()]);
        let code = comment.replace_all(body, "");
        let unlogged = logged.replace_all(&code, "");
        // The test's own name is no evidence that it runs the gate it is named after.
        let after_signature = unlogged
            .split_once('{')
            .map_or(&*unlogged, |(_, rest)| rest);

        let calls_helper = after_signature
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|word| helpers.iter().any(|h| h == word));
        if calls_helper {
            continue;
        }
        if !(test_asserts.is_match(&code) && invocation.is_match(after_signature)) {
            findings.push(format!("{name} lacks failure assertion or gate invocation"));
        } else if !single_phase.iter().any(|s| s == name) && sites(after_signature) < 2 {
            findings.push(format!(
                "{name} invokes its gate once -- no red/green pair around a mutation"
            ));
        }
    }
    let summary = format!(
        "{} negative test(s) keep the red/green contract",
        tests.len()
    );
    Ok(Check::of(findings, summary))
}

fn pipefail_grep_lint(root: &Path) -> Result<Check, String> {
    let Some(content) = negatives(root)? else {
        return Ok(no_harness());
    };
    let prints = regex(r"\b(echo|printf)\b")?;
    let mut findings = Vec::new();
    for (i, line) in content.lines().enumerate() {
        let code = line.trim().split('#').next().unwrap_or_default();
        let source = code.split('|').next().unwrap_or_default();
        if (code.contains("| grep") || code.contains("|grep")) && !prints.is_match(source) {
            findings.push(format!("line {}: {code}", i + 1));
        }
    }
    let summary = format!("no grep in {NEGATIVES} reads from a command that can fail");
    Ok(Check::of(findings, summary))
}

fn skip_list_covered(root: &Path) -> Result<Check, String> {
    if !root.join(SSOT).is_file() {
        return Err("a required SSOT file is missing, so nothing was compared".into());
    }
    let ssot = ssot(root)?;
    let suites = at(&ssot, "ci.globs.agent-pipe");
    let key = |name: &str| suites.and_then(|s| s.get(name));
    let named = |name: &str| key(name)?.as_str().filter(|v| !v.is_empty());

    let mut findings = Vec::new();
    if let (Some(dir), Some(glob)) = (named("dir"), named("glob")) {
        let none = toml::Value::Array(Vec::new());
        let skip = key("skip")
            .filter(|s| s.as_str() != Some(""))
            .unwrap_or(&none);
        let reason = key("skip_reason");
        let unexplained = reason.is_none_or(|r| r.as_str().is_some_and(|r| r.trim().is_empty()));
        match skip.as_array() {
            None => findings.push("[ci.globs.agent-pipe].skip is not a list".to_owned()),
            Some(skip) => {
                if !skip.is_empty() && unexplained {
                    findings.push("[ci.globs.agent-pipe].skip carries no skip_reason".to_owned());
                }
                let pattern = glob::Pattern::new(glob).ok();
                for entry in skip {
                    let is_suite = entry.as_str().is_some_and(|file| {
                        pattern.as_ref().is_some_and(|p| p.matches(file))
                            && root.join(dir).join(file).is_file()
                    });
                    if !is_suite {
                        findings.push(format!(
                            "[ci.globs.agent-pipe].skip names {}, which is no {dir}/{glob} suite -- a stale skip would exempt the next suite given that name",
                            repr(entry)
                        ));
                    }
                }
            }
        }
    } else {
        findings.push("[ci.globs.agent-pipe] is absent or names no dir/glob -- the agent-pipe suites would run in no tier".to_owned());
    }

    for workflow in [
        ".github/workflows/mios-ci.yml",
        ".forgejo/workflows/build-mios.yml",
    ] {
        let path = root.join(workflow);
        if !path.is_file() {
            continue;
        }
        let text = text_lossy(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if text.contains("SKIP=") {
            findings.push(format!(
                "{workflow} carries an inline SKIP= list, which shadows [ci.globs.agent-pipe].skip"
            ));
        }
    }
    Ok(Check::of(
        findings,
        "the skip list is SSOT-owned and no workflow shadows it",
    ))
}

/// Success, stdout and stderr of `command`, and how it ended when it said nothing.
fn run(command: &mut Command) -> Result<(bool, String, String, String), String> {
    let out = command
        .output()
        .map_err(|e| format!("{} could not be run: {e}", command.get_program().display()))?;
    let silent = format!("exit {}, no diagnostic", out.status.code().unwrap_or(-1));
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Ok((
        out.status.success(),
        text(&out.stdout),
        text(&out.stderr),
        silent,
    ))
}

fn template_self_conformance(root: &Path) -> Result<Check, String> {
    let root = std::path::absolute(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let corpus = root.join(TEMPLATES);
    let scaffolder = root.join("usr/libexec/mios/mios-new");
    let grader = root.join("usr/libexec/mios/check-template-conformance");
    let missing: Vec<_> = [
        (&corpus, corpus.is_dir()),
        (&scaffolder, scaffolder.is_file()),
        (&grader, grader.is_file()),
    ]
    .into_iter()
    .filter(|(_, there)| !there)
    .map(|(path, _)| under(path, &root))
    .collect();
    if !missing.is_empty() {
        return Ok(Check::cannot_run(format!(
            "template self-conformance subject missing: {}",
            missing.join(", ")
        )));
    }

    let mut templates: Vec<String> = std::fs::read_dir(&corpus)
        .map_err(|e| format!("{}: {e}", corpus.display()))?
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    if templates.len() < MIN_TEMPLATES {
        return Ok(Check::cannot_run(format!(
            "template corpus is {} file(s); the canonical set is far larger, so this run examined an incomplete corpus",
            templates.len()
        )));
    }
    templates.sort();
    templates.retain(|name| name != "conformance-grandfathered.list" && name != "PLACEHOLDERS.md");

    let mut findings = Vec::new();
    let mut notes = Vec::new();
    let mut scaffolded = 0;
    for template in &templates {
        // One root per template: match patterns anchor at the root, and two types can claim one
        // destination.
        let scaffold = tempfile::tempdir().map_err(|e| format!("no scratch directory: {e}"))?;
        // Both programs are run as files, so either may be a script or a compiled binary.
        // The scaffolder prefers installed templates unless told otherwise.
        let (ok, stdout, stderr, silent) = run(Command::new(&scaffolder)
            .args([template, "testmock"])
            .env("MIOS_DRIFT_CHECK_ROOT", scaffold.path())
            .env("MIOS_THEME_ROOT", scaffold.path())
            .env("MIOS_TEMPLATES_DIR", &corpus))?;
        if !ok {
            let said = if stderr.is_empty() { stdout } else { stderr };
            let said = Some(said.trim()).filter(|s| !s.is_empty());
            findings.push(format!(
                "Template {} failed to scaffold: {}",
                repr_str(template),
                said.unwrap_or(&silent)
            ));
            continue;
        }
        scaffolded += 1;

        // SSOT and the grandfather list come from the real tree; --root walks only the scaffold.
        let (ok, stdout, stderr, silent) = run(Command::new(&grader)
            .arg("--root")
            .arg(scaffold.path())
            .env("MIOS_THEME_ROOT", &root)
            .env("MIOS_TOML_ROOT", &root))?;
        if ok {
            // The grader also exits 0 when it skips, saying so on stderr.
            for warning in stderr.lines().filter(|l| !l.trim().is_empty()) {
                if !notes.iter().any(|n| n == warning) {
                    notes.push(warning.to_owned());
                }
            }
            continue;
        }
        let said = stdout + &stderr;
        let mut detail: Vec<_> = said
            .lines()
            .filter(|l| l.contains(": Missing") || l.contains("Out-of-order"))
            .map(str::trim)
            .collect();
        if detail.is_empty() {
            detail.push(
                Some(said.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&silent),
            );
        }
        findings.extend(detail.iter().map(|line| {
            format!(
                "template {} scaffolds a non-conforming file: {line}",
                repr_str(template)
            )
        }));
    }
    if scaffolded == 0 {
        return Ok(Check::cannot_run(
            "no template scaffolded, so nothing was examined",
        ));
    }
    let summary =
        format!("{scaffolded} template(s) scaffold to a file the conformance check accepts");
    Ok(Check {
        notes,
        ..Check::of(findings, summary)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (file, text) in files {
            let path = tmp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        tmp
    }

    const HARNESS: &str = r#"_neg_gate() { bash automation/98-drift-checks.sh "$1"; }
_plant_case() {
    if _neg_gate "$1"; then die "passed despite probe"; fi
    _neg_gate "$1" || die "failed after restore"
}
test_two_phase() {
    if _neg_gate check_x; then die "passed despite drift"; fi
    _neg_gate check_x || die "failed after restore"
}
test_by_helper() {
    _plant_case check_x
}
"#;

    #[test]
    fn a_negative_test_must_prove_red_and_green() {
        let clean = tree(&[(NEGATIVES, HARNESS)]);
        let check = negatives_are_effective(clean.path()).unwrap();
        assert_eq!(check.findings, [""; 0]);

        let broken = format!(
            "{HARNESS}test_check_once() {{\n    if _neg_gate check_x; then die \"no\"; fi\n}}\n\
             test_exempt() {{\n    _neg_gate check_x && die \"no\"\n}}\n\
             test_check_inert() {{\n    log \"Testing check_x\"\n    die \"x\" # tools/x\n}}\n\
             main() {{\n    _neg_gate check_x || die \"x\"\n    _neg_gate check_x\n}}\n"
        );
        let exempt = "[drift.negatives_effective]\nsingle_phase = [\"test_exempt\"]\n";
        let broken = tree(&[(NEGATIVES, &broken), (SSOT, exempt)]);
        let check = negatives_are_effective(broken.path()).unwrap();
        assert_eq!(
            check.findings,
            [
                "test_check_once invokes its gate once -- no red/green pair around a mutation",
                "test_check_inert lacks failure assertion or gate invocation",
            ]
        );
    }

    #[test]
    fn a_helper_defined_inside_a_test_still_counts() {
        let harness = "test_outer() {\n_inner() {\n    check_a && die x\n    check_a || die x\n}\n    _inner\n}\n\
                       test_user() {\n    _inner\n}\n";
        let tmp = tree(&[(NEGATIVES, harness)]);
        let check = negatives_are_effective(tmp.path()).unwrap();
        assert_eq!(check.findings, [""; 0]);
    }

    #[test]
    fn a_grep_fed_by_anything_but_echo_or_printf_is_reported() {
        let clean = "# cat x | grep y\necho \"$out\" | grep -q y\ntrue # ls | grep y\n";
        let clean = tree(&[(NEGATIVES, clean)]);
        assert_eq!(pipefail_grep_lint(clean.path()).unwrap().findings, [""; 0]);
        let broken = tree(&[(NEGATIVES, "true\n    cat x |grep y || die z\n")]);
        assert_eq!(
            pipefail_grep_lint(broken.path()).unwrap().findings,
            ["line 2: cat x |grep y || die z"]
        );
    }

    #[test]
    fn a_harness_that_cannot_be_read_is_not_clean() {
        let tmp = tree(&[("tests/drift-gate-negatives.sh/x", "")]);
        assert!(negatives_are_effective(tmp.path()).is_err());
        assert!(pipefail_grep_lint(tmp.path()).is_err());
    }

    #[test]
    fn a_skip_must_be_explained_and_name_a_suite() {
        let table = "[ci.globs.agent-pipe]\ndir = \"d\"\nglob = \"test_*.py\"\n";
        let explained = format!("{table}skip = [\"test_a.py\"]\nskip_reason = \"why\"\n");
        let clean = tree(&[(SSOT, &explained), ("d/test_a.py", "")]);
        let check = skip_list_covered(clean.path()).unwrap();
        assert_eq!(check.findings, [""; 0]);

        let stale = format!("{table}skip = [\"test_gone.py\"]\n");
        let workflow = ".github/workflows/mios-ci.yml";
        let broken = tree(&[(SSOT, &stale), (workflow, "run: SKIP=a x\n")]);
        assert_eq!(
            skip_list_covered(broken.path()).unwrap().findings,
            [
                "[ci.globs.agent-pipe].skip carries no skip_reason",
                "[ci.globs.agent-pipe].skip names 'test_gone.py', which is no d/test_*.py suite -- a stale skip would exempt the next suite given that name",
                ".github/workflows/mios-ci.yml carries an inline SKIP= list, which shadows [ci.globs.agent-pipe].skip",
            ]
        );
        let empty = tree(&[(SSOT, "")]);
        assert_eq!(
            skip_list_covered(empty.path()).unwrap().findings,
            ["[ci.globs.agent-pipe] is absent or names no dir/glob -- the agent-pipe suites would run in no tier"]
        );
        assert_eq!(
            skip_list_covered(tree(&[]).path()).unwrap_err(),
            "a required SSOT file is missing, so nothing was compared"
        );
    }

    /// Written by a child process: a descriptor left open for writing in this one would make
    /// running the script fail while other tests start programs.
    fn script(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let write = r#"printf '#!/bin/sh\n%s\n' "$2" >"$1" && chmod +x "$1""#;
        let done = Command::new("sh")
            .args(["-c", write, "sh"])
            .arg(path)
            .arg(text)
            .status();
        assert!(done.unwrap().success());
    }

    #[test]
    fn every_template_must_scaffold_to_a_conforming_file() {
        let names: Vec<_> = (0..MIN_TEMPLATES)
            .map(|i| format!("{TEMPLATES}/t{i:02}"))
            .collect();
        let files: Vec<_> = names.iter().map(|n| (n.as_str(), "")).collect();
        let tmp = tree(&files);
        let (scaffolder, grader) = (
            "usr/libexec/mios/mios-new",
            "usr/libexec/mios/check-template-conformance",
        );
        let check = template_self_conformance(tmp.path()).unwrap();
        assert_eq!(
            check.cannot_run.unwrap(),
            format!("template self-conformance subject missing: {scaffolder}, {grader}")
        );

        script(
            tmp.path(),
            scaffolder,
            r#"touch "$MIOS_DRIFT_CHECK_ROOT/$1""#,
        );
        script(
            tmp.path(),
            grader,
            r#"echo "Warning: skipped" >&2; [ "$1" = --root ] && [ -d "$2" ]"#,
        );
        let check = template_self_conformance(tmp.path()).unwrap();
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(check.notes, ["Warning: skipped"]);

        script(
            tmp.path(),
            scaffolder,
            r#"[ "$1" != t00 ] || { echo boom >&2; exit 1; }; touch "$MIOS_DRIFT_CHECK_ROOT/$1""#,
        );
        script(
            tmp.path(),
            grader,
            r#"[ ! -e "$2/t01" ] || { echo noise; echo "    t01: Missing AI-hint" >&2; exit 1; }
[ ! -e "$2/t02" ] || exit 3"#,
        );
        assert_eq!(
            template_self_conformance(tmp.path()).unwrap().findings,
            [
                "Template 't00' failed to scaffold: boom",
                "template 't01' scaffolds a non-conforming file: t01: Missing AI-hint",
                "template 't02' scaffolds a non-conforming file: exit 3, no diagnostic",
            ]
        );

        script(tmp.path(), scaffolder, "exit 1");
        let check = template_self_conformance(tmp.path()).unwrap();
        assert_eq!(
            check.cannot_run.unwrap(),
            "no template scaffolded, so nothing was examined"
        );

        std::fs::remove_file(tmp.path().join(&names[0])).unwrap();
        let check = template_self_conformance(tmp.path()).unwrap();
        assert!(check
            .cannot_run
            .unwrap()
            .starts_with("template corpus is 19 file(s)"));
    }
}
