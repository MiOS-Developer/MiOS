// AI-hint: Self-test, negative test coverage, and hermeticity checks for miosd drift runner.
// AI-related: tests/drift-gate-negatives.sh, .github/workflows/mios-ci.yml

use super::{Check, DriftCtx, Verdict};

pub struct NegativeTestCoverageCheck;
impl Check for NegativeTestCoverageCheck {
    fn id(&self) -> &'static str {
        "check_negative_test_coverage"
    }
    fn describe(&self) -> &'static str {
        "Assert every registered check has a corresponding test in drift-gate-negatives.sh"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-gate", &["negative-coverage"])
    }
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

    /// `mios-gate negative-coverage` is a native tool. A stand-in at the
    /// checkout path the resolver tries for the fixture root accepts only
    /// `negative-coverage --root <root>`, records that it ran, and fails when a
    /// planted uncovered check is present -- the tool's exit contract.
    #[cfg(unix)]
    #[test]
    fn negative_test_coverage_maps_native_exit_both_ways() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let rel = "tools/native/target/release/mios-gate";
        put(
            root,
            rel,
            "#!/bin/sh\n\
             if [ \"$#\" -ne 3 ] || [ \"$1\" != negative-coverage ] || [ \"$2\" != --root ]; then echo \"unexpected arguments: $*\" >&2; exit 64; fi\n\
             : > \"$3/.fake-ran\"\n\
             if [ -e \"$3/uncovered\" ]; then echo 'check_planted: no negative test'; exit 1; fi\n\
             echo 'negative-coverage: 2 check(s) covered'\n",
        );
        std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut ctx = DriftCtx::new(root.into(), false);
        ctx.tool_dir = Some(root.join("tools/native/target/release"));
        let verdict = NegativeTestCoverageCheck.run(&ctx);
        assert!(
            root.join(".fake-ran").exists(),
            "fixture tool shadowed (MIOS_GATE_BIN / MIOS_NATIVE_BIN_DIR or a built tool?): {verdict:?}"
        );
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("2 check(s) covered")),
            "{verdict:?}"
        );
        put(root, "uncovered", "x\n");
        let verdict = NegativeTestCoverageCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("check_planted: no negative test")),
            "{verdict:?}"
        );
    }
}
