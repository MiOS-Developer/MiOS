// AI-hint: Names registry drift check using the native generate-names-registry binary.
// AI-related: tools/native/generate-names-registry, usr/share/mios/names.generated.txt, usr/share/mios/referenced_names.txt

use super::{Check, DriftCtx, Verdict};

pub struct NamesRegistryCheck;
impl Check for NamesRegistryCheck {
    fn id(&self) -> &'static str {
        "check_names_registry"
    }
    fn describe(&self) -> &'static str {
        "Assert generated names registry matches SSOT referenced names"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        // The gate is read-only: the generator's --check renders both
        // projections in memory and compares, so a workspace test run (with or
        // without MIOS_NATIVE_BIN_DIR) never rewrites a tracked file, not even
        // transiently under a concurrent reader.
        let Some(bin) = super::regen::resolve_native_generator(ctx, "generate-names-registry")
        else {
            return Verdict::Fail(
                "native generator not built: generate-names-registry -- build it: cd tools/native && cargo build -p generate-names-registry".into(),
            );
        };
        let mut cmd = std::process::Command::new(&bin);
        cmd.arg("--check").env_clear().current_dir(&ctx.root);
        for key in ["PATH", "HOME", "USERPROFILE", "SystemRoot", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.env("MIOS_ROOT", &ctx.root)
            .env("MIOS_DRIFT_ROOT", &ctx.root);
        match cmd.output() {
            Err(e) => Verdict::Fail(format!("execute {}: {e}", bin.display())),
            Ok(o) if o.status.success() => {
                Verdict::Pass("names registry projections match (read-only --check)".into())
            }
            Ok(o) => Verdict::Fail(format!(
                "names registry drifted: {}; run tools/sync-generated.sh",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::modules::table::*;
    use super::super::regen::{regen_and_compare_native, resolve_native_generator};
    use super::*;

    const RELEASE: &str = "tools/native/target/release";

    /// Runs a check and turns any verdict into a failure if it touched `artifact`.
    struct ReadOnly(&'static str, fn(&DriftCtx) -> Verdict);
    impl Check for ReadOnly {
        fn id(&self) -> &'static str {
            self.0
        }
        fn describe(&self) -> &'static str {
            self.0
        }
        fn run(&self, ctx: &DriftCtx) -> Verdict {
            let artifact = ctx.root.join("artifact");
            let before = std::fs::read(&artifact).unwrap();
            let verdict = (self.1)(ctx);
            if std::fs::read(&artifact).unwrap() == before {
                verdict
            } else {
                Verdict::Fail(format!("the check rewrote artifact ({verdict})"))
            }
        }
    }

    #[test]
    fn names_check_is_read_only_and_needs_its_generator() {
        // Its programs would answer for those of this test.
        std::env::remove_var("MIOS_NATIVE_BIN_DIR");
        // Without --check it writes, as the real generator does.
        let generator = "#!/bin/sh\n\
             if [ \"$*\" != --check ]; then echo rewritten > \"$MIOS_ROOT/artifact\"; exit 0; fi\n\
             cmp -s \"$MIOS_ROOT/artifact\" \"$MIOS_DRIFT_ROOT/expected\" || { echo 'artifact is stale' >&2; exit 1; }\n";
        let program = format!("{RELEASE}/generate-names-registry");
        let base = || vec![file("artifact", "before"), file("expected", "before")];
        let absent = ReadOnly("a generator that is not built", |ctx| {
            regen_and_compare_native(ctx, "mios-fixture-deliberately-absent", &["artifact"])
        });
        // Even with both formats present, the current platform determines selection.
        let selected = ReadOnly("generator selection", |ctx| match resolve_native_generator(
            ctx,
            "fixture-native",
        ) {
            Some(path) => Verdict::Pass(path.display().to_string()),
            None => Verdict::Fail("none".into()),
        });
        let suffix = std::env::consts::EXE_SUFFIX;
        let formats = |dir: &str| {
            [
                file(format!("{dir}/fixture-native"), "ELF"),
                file(format!("{dir}/fixture-native.exe"), "PE"),
            ]
        };
        let debug = "tools/native/target/debug";
        assert_rows(vec![
            (
                &ReadOnly("check_names_registry", |ctx| NamesRegistryCheck.run(ctx)),
                base().into_iter().chain([file(&program, generator)]).collect(),
                vec![
                    row("projections match", vec![], "[PASS] names registry projections match (read-only --check)"),
                    row("projections are stale", vec![file("expected", "after")], "[FAIL] names registry drifted: artifact is stale; run tools/sync-generated.sh"),
                    row("a generator that is not built", vec![gone(&program)], "[FAIL] native generator not built: generate-names-registry -- build it: *"),
                    row("a generator that cannot run", vec![file(&program, "#!/nonexistent/interpreter\n")], "[FAIL] execute */generate-names-registry: *"),
                ],
            ),
            (
                &absent,
                base(),
                vec![row("nothing is rewritten", vec![], "[FAIL] native generator not built: mios-fixture-deliberately-absent -- build it: *")],
            ),
            (
                &selected,
                base(),
                vec![
                    row("release before debug", formats(RELEASE).into_iter().chain(formats(debug)).collect(), format!("[PASS] */{RELEASE}/fixture-native{suffix}")),
                    row("debug alone", formats(debug).into(), format!("[PASS] */{debug}/fixture-native{suffix}")),
                    row("neither", vec![], "[FAIL] none"),
                ],
            ),
        ]);
    }
}
