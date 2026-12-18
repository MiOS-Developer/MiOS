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
        if !ctx.git_ok && ctx.incomplete_tree {
            return Verdict::Skip("Incomplete git work tree".to_string());
        }

        // The gate is read-only: the generator's --check renders both
        // projections in memory and compares, so a workspace test run (with or
        // without MIOS_NATIVE_BIN_DIR) never rewrites a tracked file, not even
        // transiently under a concurrent reader (task_3592).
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
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::regen::{regen_and_compare_native, resolve_native_generator};
    use super::super::{DriftCtx, Verdict};
    use std::fs;
    #[test]
    fn resolution_uses_current_platform_and_prefers_release() {
        let root = tempfile::tempdir().unwrap();
        let ctx = DriftCtx {
            root: root.path().into(),
            soft: false,
            in_image: false,
            git_ok: true,
            incomplete_tree: false,
            tool_dir: None,
        };
        let dir = root.path().join("tools/native/target/release");
        fs::create_dir_all(&dir).unwrap();
        // Even with both formats present, the current platform determines selection.
        fs::write(dir.join("fixture-native"), b"ELF").unwrap();
        fs::write(dir.join("fixture-native.exe"), b"PE").unwrap();
        assert_eq!(
            resolve_native_generator(&ctx, "fixture-native"),
            Some(dir.join(format!("fixture-native{}", std::env::consts::EXE_SUFFIX)))
        );
    }
    #[test]
    fn absent_generator_is_a_failure_without_mutation() {
        let root = tempfile::tempdir().unwrap();
        let ctx = DriftCtx {
            root: root.path().into(),
            soft: false,
            in_image: false,
            git_ok: true,
            incomplete_tree: false,
            tool_dir: None,
        };
        fs::write(root.path().join("artifact"), b"before").unwrap();
        let verdict =
            regen_and_compare_native(&ctx, "mios-fixture-deliberately-absent-0710", &["artifact"]);
        assert!(
            matches!(verdict, Verdict::Fail(ref text) if text.contains("native generator not built"))
        );
        assert_eq!(fs::read(root.path().join("artifact")).unwrap(), b"before");
    }
}
