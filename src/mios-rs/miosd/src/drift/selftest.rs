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

#[cfg(all(test, unix))]
mod tests {
    use super::super::regen::testkit::{run_rows, Edit};
    use super::*;

    #[test]
    fn committed_soft_mode_is_found_in_every_scanned_source() {
        const BUILD: &str = "automation/build.sh";
        const CI: &str = ".github/workflows/ci.yml";
        const FORGE: &str = ".forgejo/workflows/ci.yaml";
        const EMPTY: &str = "[FAIL] CI/build hard enforcement: no subjects examined";
        let clean =
            |count: usize| format!("[PASS] CI/build hard enforcement: {count} subject(s) examined");
        let found = |at: &str| format!("[FAIL] {at}: committed soft-mode override");
        let zero: [Edit; 4] = [
            (BUILD, Some("")),
            ("Justfile", Some("")),
            (CI, Some("")),
            (FORGE, Some("")),
        ];
        let rows: Vec<(&str, Vec<Edit>, String)> = vec![
            // A non-YAML file under workflows is not a subject.
            ("clean, with the override in a note", vec![], clean(4)),
            (
                "exported in the build script",
                vec![(BUILD, Some("#!/bin/bash\nexport MIOS_DRIFT_CHECK_SOFT=1\n"))],
                found("automation/build.sh:2"),
            ),
            (
                "before a Justfile command",
                vec![(
                    "Justfile",
                    Some("lint:\n\tMIOS_SSOT_LINT_SOFT=1 miosd ssot-lint\n"),
                )],
                found("Justfile:2"),
            ),
            (
                "workflow env map",
                vec![(CI, Some("env:\n  MIOS_DRIFT_CHECK_SOFT: \"1\"\n"))],
                found(".github/workflows/ci.yml:2"),
            ),
            (
                "shell assignment in a workflow",
                vec![(CI, Some("on: push\nMIOS_DRIFT_CHECK_SOFT=1\n"))],
                found(".github/workflows/ci.yml:2"),
            ),
            (
                "second forge's env map",
                vec![(FORGE, Some("env:\n  MIOS_SSOT_LINT_SOFT: '1'\n"))],
                found(".forgejo/workflows/ci.yaml:2"),
            ),
            (
                "explicitly off",
                vec![(
                    "Justfile",
                    Some("drift:\n\tMIOS_DRIFT_CHECK_SOFT=0 miosd drift-check\n"),
                )],
                clean(4),
            ),
            (
                "required source missing",
                vec![(BUILD, None)],
                "[FAIL] automation/build.sh: OS ERROR".into(),
            ),
            ("every source zero bytes", zero.to_vec(), EMPTY.into()),
            (
                "one source not zero bytes",
                [&zero[..1], &zero[2..]].concat(),
                clean(1),
            ),
            (
                "no workflow directories",
                vec![(".github", None), (".forgejo", None)],
                clean(2),
            ),
        ];
        // Justfile assignment syntax commits soft mode as surely as `VAR=1 cmd`;
        // an assignment to 0, empty or false does not.
        let assigned = [
            ("export MIOS_SSOT_LINT_SOFT := '1'", true),
            ("export MIOS_DRIFT_CHECK_SOFT := \"1\"", true),
            ("MIOS_SSOT_LINT_SOFT := \"1\"", true),
            ("MIOS_DRIFT_CHECK_SOFT := 1", true),
            ("MIOS_SSOT_LINT_SOFT:='1'", true),
            ("export MIOS_SSOT_LINT_SOFT := '0'", false),
            ("export MIOS_DRIFT_CHECK_SOFT := \"\"", false),
            ("MIOS_SSOT_LINT_SOFT := ''", false),
            ("MIOS_DRIFT_CHECK_SOFT := 0", false),
            ("MIOS_SSOT_LINT_SOFT := \"false\"", false),
            ("export MIOS_DRIFT_CHECK_SOFT := 'false'", false),
        ]
        .map(|(line, soft)| {
            let want = if soft { found("Justfile:2") } else { clean(4) };
            (
                line,
                format!("set export\n{line}\nlint:\n\tjust lint\n"),
                want,
            )
        });
        let assigned: Vec<(&str, Vec<Edit>, String)> = assigned
            .iter()
            .map(|(line, body, want)| {
                (*line, vec![("Justfile", Some(body.as_str()))], want.clone())
            })
            .collect();
        let rows: Vec<_> = rows
            .iter()
            .chain(&assigned)
            .map(|(name, edits, want)| (*name, edits.as_slice(), want.as_str()))
            .collect();
        run_rows(
            &SoftModeNotCommittedCheck,
            &[
                (BUILD, Some("#!/bin/bash\nset -eu\n")),
                ("Justfile", Some("build:\n\tjust lint\n")),
                (CI, Some("on: push\n")),
                (FORGE, Some("on: push\n")),
                (
                    ".github/workflows/notes.txt",
                    Some("MIOS_DRIFT_CHECK_SOFT=1\n"),
                ),
            ],
            &rows,
        );
    }

    #[test]
    fn every_defined_check_needs_a_negative_test_or_an_exemption() {
        const TOML: &str = "usr/share/mios/mios.toml";
        const PASS: &str = "[PASS] defined drift checks with a negative test or an exemption: 2 subject(s) examined";
        const NO_CEILING: &str = "[FAIL] [testing.negative_coverage_exempt].max_exempt is missing; the exemption roster needs a shrink-only ceiling";
        let roster = |exempt: &str| {
            format!("[testing.negative_coverage_exempt]\nmax_exempt = 1\nexempt = [{exempt}]\n")
        };
        run_rows(
            &NegativeTestCoverageCheck,
            &[
                (CHECKS_SH, Some("check_alpha() {\n  :\n}\ncheck_beta()  {\n  :\n}\nmain() {\n  _run_check check_alpha\n}\n")),
                (NEGATIVES_SH, Some("test_a() {\n check_alpha\n check_beta\n}\n")),
                (TOML, Some(&roster(""))),
            ],
            &[
                ("every check has a negative test", &[], PASS),
                ("the uncovered check is exempt",
                 &[(NEGATIVES_SH, Some("check_alpha\n")), (TOML, Some(&roster("\"check_beta\"")))], PASS),
                // check_beta is defined but never dispatched, and check_beta_x is another name.
                ("uncovered and not exempt", &[(NEGATIVES_SH, Some("check_alpha\ncheck_beta_x\n"))],
                 "[FAIL] Required check 'check_beta' has no negative test in tests/drift-gate-negatives.sh and is not exempt"),
                ("roster above its ceiling",
                 &[(NEGATIVES_SH, Some("")), (TOML, Some(&roster("\"check_alpha\", \"check_beta\"")))],
                 "[FAIL] exemption roster holds 2 checks, above its shrink-only ceiling max_exempt=1"),
                ("ceiling missing", &[(TOML, Some(&roster("").replace("max_exempt = 1\n", "")))], NO_CEILING),
                ("ceiling is not a number", &[(TOML, Some(&roster("").replace("= 1", "= \"1\"")))], NO_CEILING),
                ("no exemption table", &[(TOML, Some("[meta]\n"))], NO_CEILING),
                ("exempt entry is no check", &[(TOML, Some(&roster("\"check_gone\"")))],
                 "[FAIL] exempt entry 'check_gone' is not a defined check; remove it from the roster"),
                ("no definitions", &[(CHECKS_SH, Some("echo\n"))],
                 "[FAIL] no check_*() definitions found in automation/98-drift-checks.sh; an empty required set proves nothing"),
                ("negative tests missing", &[(NEGATIVES_SH, None)], "[FAIL] tests/drift-gate-negatives.sh: OS ERROR"),
                ("gate script missing", &[(CHECKS_SH, None)], "[FAIL] automation/98-drift-checks.sh: OS ERROR"),
                ("SSOT missing", &[(TOML, None)], "[FAIL] usr/share/mios/mios.toml: OS ERROR"),
            ],
        );
    }
}
