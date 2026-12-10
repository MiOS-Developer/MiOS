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
            let pattern =
                regex::Regex::new(r#"MIOS_(?:DRIFT_CHECK|SSOT_LINT)_SOFT\s*(?:=|:)\s*['\"]?1"#)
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
}
