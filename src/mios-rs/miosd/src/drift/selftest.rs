// AI-hint: Refuses a committed setting that lets the drift gate pass with findings.
// AI-related: .github/workflows/mios-ci.yml

use super::{Check, DriftCtx, Verdict};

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
}
