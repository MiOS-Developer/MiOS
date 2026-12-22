// AI-hint: Self-test, negative test coverage, and hermeticity checks for miosd drift runner.
// AI-related: tests/drift-gate-negatives.sh, .github/workflows/mios-ci.yml

use super::{Check, DriftCtx, Verdict};
use std::collections::BTreeSet;

pub struct NegativeTestCoverageCheck;
impl Check for NegativeTestCoverageCheck {
    fn id(&self) -> &'static str {
        "check_negative_test_coverage"
    }
    fn describe(&self) -> &'static str {
        "Assert every defined check has a negative test in drift-gate-negatives.sh or an exemption"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict(negative_coverage(ctx))
    }
}

const CHECKS_SH: &str = "automation/98-drift-checks.sh";
const NEGATIVES_SH: &str = "tests/drift-gate-negatives.sh";
const EXEMPT: &str = "testing.negative_coverage_exempt";

/// The required set is every check DEFINED in the gate script, not only those main()
/// dispatches: a check nobody calls yet must not dodge its negative test.
fn negative_coverage(ctx: &DriftCtx) -> super::audit::Audit {
    let read = |path: &str| {
        std::fs::read(ctx.root.join(path))
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(|e| format!("{path}: {e}"))
    };
    let names = |pattern: &str, text: &str| -> Result<BTreeSet<String>, String> {
        let pattern = regex::Regex::new(pattern).map_err(|e| e.to_string())?;
        Ok(pattern
            .captures_iter(text)
            .filter_map(|c| c.get(1).map(|m| m.as_str().to_owned()))
            .collect())
    };
    let covered = names(r"(check_[a-z0-9_]+)\b", &read(NEGATIVES_SH)?)?;
    let defined = names(
        r"(?m)^(check_[a-z0-9_]+)\(\)\s*\{",
        &read(CHECKS_SH)?.replace('\r', "\n"),
    )?;
    let doc = super::audit::ssot(ctx)?;
    let register = super::audit::at(&doc, EXEMPT).ok();
    let exempt: BTreeSet<String> = match register.and_then(|r| r.get("exempt")) {
        Some(_) => super::audit::strings(&doc, &format!("{EXEMPT}.exempt"))?
            .into_iter()
            .collect(),
        None => BTreeSet::new(),
    };

    let mut errors = Vec::new();
    if defined.is_empty() {
        errors.push(format!(
            "no check_*() definitions found in {CHECKS_SH}; an empty required set proves nothing"
        ));
    }
    match register
        .and_then(|r| r.get("max_exempt"))
        .and_then(toml::Value::as_integer)
    {
        None => errors.push(format!(
            "[{EXEMPT}].max_exempt is missing; the exemption roster needs a shrink-only ceiling"
        )),
        Some(ceiling) if i64::try_from(exempt.len()).map_or(true, |held| held > ceiling) => errors
            .push(format!(
            "exemption roster holds {} checks, above its shrink-only ceiling max_exempt={ceiling}",
            exempt.len()
        )),
        Some(_) => {}
    }
    for check in exempt.difference(&defined) {
        errors.push(format!(
            "exempt entry '{check}' is not a defined check; remove it from the roster"
        ));
    }
    for check in &defined {
        if !exempt.contains(check) && !covered.contains(check) {
            errors.push(format!(
                "Required check '{check}' has no negative test in {NEGATIVES_SH} and is not exempt"
            ));
        }
    }
    // An empty required set already has its own finding above.
    super::audit::finish(
        defined.len().max(1),
        errors,
        "defined drift checks with a negative test or an exemption",
    )
}

pub struct SoftModeNotCommittedCheck;
impl Check for SoftModeNotCommittedCheck {
    fn id(&self) -> &'static str {
        "check_soft_mode_not_committed"
    }
    fn describe(&self) -> &'static str {
        "Assert no MIOS_DRIFT_CHECK_SOFT=1 mode is committed in workflows or Justfile"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict((|| {
            let mut paths = vec!["automation/build.sh".to_owned(), "Justfile".to_owned()];
            for directory in [".github/workflows", ".forgejo/workflows"] {
                if ctx.root.join(directory).exists() {
                    paths.extend(
                        super::audit::files(&ctx.root, directory)?
                            .into_iter()
                            .filter(|p| p.ends_with(".yml") || p.ends_with(".yaml")),
                    );
                }
            }
            let (mut examined, mut errors) = (0, Vec::new());
            // `=` (shell, `VAR=1 cmd`), `:` (YAML env maps) and `:=` (Justfile
            // assignments, `export` or plain; under `set export` the plain form
            // reaches recipes as an env var too).
            let pattern =
                regex::Regex::new(r#"MIOS_(?:DRIFT_CHECK|SSOT_LINT)_SOFT\s*(?:=|:=?)\s*['\"]?1"#)
                    .map_err(|e| e.to_string())?;
            for path in &paths {
                let text = super::audit::read(&ctx.root, path)?;
                // A zero-byte workflow cannot commit anything: not a subject.
                if text.is_empty() {
                    continue;
                }
                examined += 1;
                for (line, body) in text.lines().enumerate() {
                    if pattern.is_match(body) {
                        errors.push(format!("{path}:{}: committed soft-mode override", line + 1));
                    }
                }
            }
            super::audit::finish(examined, errors, "CI/build hard enforcement")
        })())
    }
}

#[cfg(test)]
mod empty_subject_tests {
    use super::*;
    use std::path::Path;

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn passes(check: &dyn Check, root: &Path) -> bool {
        matches!(
            check.run(&DriftCtx::new(root.into(), false)),
            Verdict::Pass(_)
        )
    }

    #[test]
    fn zero_byte_workflows_are_not_scanned_subjects() {
        let temp = tempfile::tempdir().unwrap();
        put(temp.path(), "automation/build.sh", "");
        put(temp.path(), "Justfile", "");
        put(temp.path(), ".github/workflows/ci.yml", "");
        assert!(!passes(&SoftModeNotCommittedCheck, temp.path()));
        put(temp.path(), "Justfile", "build:\n\tjust lint\n");
        assert!(passes(&SoftModeNotCommittedCheck, temp.path()));
    }

    #[test]
    fn committed_soft_mode_is_found_in_every_scanned_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        put(
            root,
            "automation/build.sh",
            "#!/bin/bash
set -eu
",
        );
        put(root, "Justfile", "build:\n\tjust lint\n");
        put(root, ".github/workflows/ci.yml", "on: push\n");
        put(root, ".forgejo/workflows/ci.yaml", "on: push\n");
        put(
            root,
            ".github/workflows/notes.txt",
            "MIOS_DRIFT_CHECK_SOFT=1\n",
        );
        let verdict = SoftModeNotCommittedCheck.run(&DriftCtx::new(root.into(), false));
        // A non-YAML file under workflows is not a subject: 4 examined, clean.
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("4 subject")),
            "{verdict:?}"
        );
        for (path, planted, line) in [
            (
                "automation/build.sh",
                "#!/bin/bash\nexport MIOS_DRIFT_CHECK_SOFT=1\n",
                2,
            ),
            (
                "Justfile",
                "lint:\n\tMIOS_SSOT_LINT_SOFT=1 miosd ssot-lint\n",
                2,
            ),
            (
                ".github/workflows/ci.yml",
                "env:\n  MIOS_DRIFT_CHECK_SOFT: \"1\"\n",
                2,
            ),
            (
                ".forgejo/workflows/ci.yaml",
                "env:\n  MIOS_SSOT_LINT_SOFT: '1'\n",
                2,
            ),
        ] {
            let before = std::fs::read_to_string(root.join(path)).unwrap();
            put(root, path, planted);
            let verdict = SoftModeNotCommittedCheck.run(&DriftCtx::new(root.into(), false));
            let want = format!("{path}:{line}: committed soft-mode override");
            assert!(
                matches!(verdict, Verdict::Fail(ref t) if t.contains(&want)),
                "{want}: {verdict:?}"
            );
            put(root, path, &before);
        }
        // Soft mode explicitly OFF is not an override.
        put(
            root,
            "Justfile",
            "drift:\n\tMIOS_DRIFT_CHECK_SOFT=0 miosd drift-check\n",
        );
        assert!(passes(&SoftModeNotCommittedCheck, root));
        // A missing required source is could-not-run.
        std::fs::remove_file(root.join("automation/build.sh")).unwrap();
        assert!(!passes(&SoftModeNotCommittedCheck, root));
    }

    /// Justfile assignment syntax (`:=`) commits soft mode as surely as
    /// `VAR=1 cmd`; assignments to 0, empty or false do not.
    #[test]
    fn justfile_assignment_soft_mode_is_found() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        put(root, "automation/build.sh", "#!/bin/bash\nset -eu\n");
        put(root, "Justfile", "build:\n\tjust lint\n");
        assert!(passes(&SoftModeNotCommittedCheck, root));
        for planted in [
            "export MIOS_SSOT_LINT_SOFT := '1'",
            "export MIOS_DRIFT_CHECK_SOFT := \"1\"",
            "MIOS_SSOT_LINT_SOFT := \"1\"",
            "MIOS_DRIFT_CHECK_SOFT := 1",
            "MIOS_SSOT_LINT_SOFT:='1'",
        ] {
            put(
                root,
                "Justfile",
                &format!("set export\n{planted}\nlint:\n\tjust lint\n"),
            );
            let verdict = SoftModeNotCommittedCheck.run(&DriftCtx::new(root.into(), false));
            assert!(
                matches!(verdict, Verdict::Fail(ref t) if t.contains("Justfile:2: committed soft-mode override")),
                "{planted}: {verdict:?}"
            );
        }
        for off in [
            "export MIOS_SSOT_LINT_SOFT := '0'",
            "export MIOS_DRIFT_CHECK_SOFT := \"\"",
            "MIOS_SSOT_LINT_SOFT := ''",
            "MIOS_DRIFT_CHECK_SOFT := 0",
            "MIOS_SSOT_LINT_SOFT := \"false\"",
            "export MIOS_DRIFT_CHECK_SOFT := 'false'",
        ] {
            put(
                root,
                "Justfile",
                &format!("set export\n{off}\nlint:\n\tjust lint\n"),
            );
            assert!(passes(&SoftModeNotCommittedCheck, root), "{off}");
        }
    }

    #[test]
    fn every_defined_check_needs_a_negative_test_or_an_exemption() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let defs = "check_alpha() {\n  :\n}\ncheck_beta()  {\n  :\n}\nmain() {\n  _run_check check_alpha\n}\n";
        let roster = |max: &str, exempt: &str| {
            format!("[testing.negative_coverage_exempt]\n{max}exempt = [{exempt}]\n")
        };
        let run = |checks: &str, negatives: &str, toml: &str| {
            put(root, CHECKS_SH, checks);
            put(root, NEGATIVES_SH, negatives);
            put(root, "usr/share/mios/mios.toml", toml);
            NegativeTestCoverageCheck.run(&DriftCtx::new(root.into(), false))
        };
        let one = "max_exempt = 1\n";
        for (negatives, exempt) in [
            ("check_alpha\ncheck_beta\n", ""),
            ("check_alpha\n", "\"check_beta\""),
        ] {
            let verdict = run(defs, negatives, &roster(one, exempt));
            assert!(
                matches!(verdict, Verdict::Pass(ref t) if t.contains("2 subject")),
                "{verdict:?}"
            );
        }
        let both = "\"check_alpha\", \"check_beta\"";
        for (checks, negatives, toml, want) in [
            // check_beta is defined but never dispatched, and check_beta_x is another name.
            (defs, "check_alpha\ncheck_beta_x\n", roster(one, ""), "Required check 'check_beta' has no negative test in tests/drift-gate-negatives.sh and is not exempt"),
            (defs, "", roster(one, both), "exemption roster holds 2 checks, above its shrink-only ceiling max_exempt=1"),
            (defs, "check_alpha check_beta", roster("", ""), "[testing.negative_coverage_exempt].max_exempt is missing; the exemption roster needs a shrink-only ceiling"),
            (defs, "check_alpha check_beta", roster(one, "\"check_gone\""), "exempt entry 'check_gone' is not a defined check; remove it from the roster"),
            ("echo\n", "check_alpha\n", roster(one, ""), "no check_*() definitions found in automation/98-drift-checks.sh; an empty required set proves nothing"),
        ] {
            let verdict = run(checks, negatives, &toml);
            assert!(matches!(verdict, Verdict::Fail(ref t) if t == want), "{want}: {verdict:?}");
        }
        std::fs::remove_file(root.join(NEGATIVES_SH)).unwrap();
        assert!(!passes(&NegativeTestCoverageCheck, root));
    }
}
