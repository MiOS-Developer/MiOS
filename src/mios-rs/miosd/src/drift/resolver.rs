// AI-hint: Resolver parity and cross-language equivalence checks for miosd drift runner.
// AI-related: tools/native/mios-resolver, automation/lib/globals.ps1, tools/lib/userenv.sh, usr/lib/mios/userenv.sh, automation/59-tools.sh

use super::{Check, DriftCtx, Verdict};

pub struct ResolverParityCheck;
impl Check for ResolverParityCheck {
    fn id(&self) -> &'static str {
        "check_userenv_parity"
    }
    fn describe(&self) -> &'static str {
        "Assert single-sourced resolver parity across shell and Python implementations"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict(userenv_parity(ctx))
    }
}

const USERENV_AUTHORITATIVE: &str = "tools/lib/userenv.sh";
const USERENV_SHIPPED: &str = "usr/lib/mios/userenv.sh";

/// The shipped twin must be byte-identical to the authoritative one, which
/// 59-tools.sh installs over it at bake. Byte-exact on purpose: both are `*.sh`
/// under one `.gitattributes` eol rule, so every checkout and bake gives them the
/// same line endings, and a twin differing only by CR is a hand-copied file whose
/// CRs would reach bash. Normalising would hide exactly that.
fn userenv_parity(ctx: &DriftCtx) -> super::audit::Audit {
    let read = |path: &str| std::fs::read(ctx.root.join(path)).map_err(|e| format!("{path}: {e}"));
    let (authoritative, shipped) = match (read(USERENV_AUTHORITATIVE), read(USERENV_SHIPPED)) {
        (Ok(authoritative), Ok(shipped)) => (authoritative, shipped),
        (left, right) => {
            // Both twins are tracked deliverables: absence is a defect, never a pass.
            let missing: Vec<_> = [left.err(), right.err()].into_iter().flatten().collect();
            return Err(format!(
                "userenv.sh twin missing, so parity is unverifiable: {}",
                missing.join("; ")
            ));
        }
    };
    // Two empty files are byte-identical, but nothing was compared: an
    // emptied authoritative twin is a defect, never parity.
    if authoritative.is_empty() {
        return Err(format!(
            "{USERENV_AUTHORITATIVE} is empty (0 bytes), so parity is unverifiable"
        ));
    }
    if authoritative == shipped {
        return Ok(format!(
            "{USERENV_SHIPPED} matches authoritative {USERENV_AUTHORITATIVE} ({} bytes)",
            shipped.len()
        ));
    }
    let line = authoritative
        .split(|b| *b == b'\n')
        .zip(shipped.split(|b| *b == b'\n'))
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| {
            authoritative
                .iter()
                .filter(|b| **b == b'\n')
                .count()
                .min(shipped.iter().filter(|b| **b == b'\n').count())
        })
        + 1;
    Err(format!(
        "{USERENV_SHIPPED}:{line}: drifted from the authoritative {USERENV_AUTHORITATIVE} ({} vs {} bytes; 59-tools.sh installs the authoritative copy) -- resync: cp {USERENV_AUTHORITATIVE} {USERENV_SHIPPED}",
        shipped.len(),
        authoritative.len()
    ))
}

pub struct GlobalsPortsCheck;
impl Check for GlobalsPortsCheck {
    fn id(&self) -> &'static str {
        "check_globals_ports"
    }
    fn describe(&self) -> &'static str {
        "Assert PowerShell globals.ps1 ports match mios.toml [ports] SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-gen", &["render-globals", "--check"])
    }
}

pub struct GlobalsImageParityCheck;
impl Check for GlobalsImageParityCheck {
    fn id(&self) -> &'static str {
        "check_globals_image_parity"
    }
    fn describe(&self) -> &'static str {
        "Assert PowerShell globals.ps1 image references match SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-gen", &["render-globals", "--check"])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn userenv_twins_must_both_exist_and_match_byte_for_byte(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctx = DriftCtx::new(root.into(), false);
        let missing = userenv_parity(&ctx).err().unwrap_or_default();
        assert!(
            missing.contains("twin missing")
                && missing.contains(USERENV_AUTHORITATIVE)
                && missing.contains(USERENV_SHIPPED),
            "{missing}"
        );
        fs::create_dir_all(root.join("tools/lib"))?;
        fs::create_dir_all(root.join("usr/lib/mios"))?;
        let body = "#!/bin/bash\n: \"${MIOS_PORTS_HERMES:=8720}\"\nexport MIOS_PORTS_HERMES\n";
        fs::write(root.join(USERENV_AUTHORITATIVE), body)?;
        let one = userenv_parity(&ctx).err().unwrap_or_default();
        assert!(
            one.contains(USERENV_SHIPPED) && !one.contains(&format!("{USERENV_AUTHORITATIVE}:")),
            "{one}"
        );
        fs::write(root.join(USERENV_SHIPPED), body)?;
        assert!(userenv_parity(&ctx)?.contains("matches authoritative"));
        fs::write(root.join(USERENV_SHIPPED), body.replace("8720", "8642"))?;
        assert!(userenv_parity(&ctx).is_err_and(|e| e
            .contains("usr/lib/mios/userenv.sh:2: drifted")
            && e.contains("resync: cp")));
        fs::write(root.join(USERENV_SHIPPED), body.replace('\n', "\r\n"))?;
        assert!(userenv_parity(&ctx).is_err_and(|e| e.contains("userenv.sh:1: drifted")));
        fs::write(root.join(USERENV_SHIPPED), format!("{body}echo extra\n"))?;
        assert!(userenv_parity(&ctx).is_err_and(|e| e.contains("userenv.sh:4: drifted")));
        Ok(())
    }

    #[test]
    fn two_empty_twins_are_not_parity() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let ctx = DriftCtx::new(root.into(), false);
        fs::create_dir_all(root.join("tools/lib"))?;
        fs::create_dir_all(root.join("usr/lib/mios"))?;
        fs::write(root.join(USERENV_AUTHORITATIVE), "")?;
        fs::write(root.join(USERENV_SHIPPED), "")?;
        assert!(userenv_parity(&ctx).is_err_and(|e| e.contains("is empty (0 bytes)")));
        fs::write(root.join(USERENV_AUTHORITATIVE), "#!/bin/bash\n")?;
        fs::write(root.join(USERENV_SHIPPED), "#!/bin/bash\n")?;
        assert!(userenv_parity(&ctx)?.contains("(12 bytes)"));
        Ok(())
    }

    /// The registered check, not only the helper: a passing twin pair is a
    /// Pass and a planted drift is a Fail through `Check::run`.
    #[test]
    fn userenv_parity_check_passes_matching_twins_and_fails_planted_drift(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir_all(root.join("tools/lib"))?;
        fs::create_dir_all(root.join("usr/lib/mios"))?;
        let body = "#!/bin/bash\nexport MIOS_X=1\n";
        fs::write(root.join(USERENV_AUTHORITATIVE), body)?;
        fs::write(root.join(USERENV_SHIPPED), body)?;
        let ctx = DriftCtx::new(root.into(), false);
        let verdict = ResolverParityCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("matches authoritative")),
            "{verdict:?}"
        );
        fs::write(root.join(USERENV_SHIPPED), body.replace("=1", "=2"))?;
        let verdict = ResolverParityCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("userenv.sh:2: drifted")),
            "{verdict:?}"
        );
        Ok(())
    }

    /// Both globals checks delegate to `mios-gen render-globals --check`. A
    /// stand-in at the checkout path the resolver tries for the fixture root
    /// accepts only that argv, records that it ran, and exits 1 when a planted
    /// `globals-drifted` file exists -- the generator's --check contract. This
    /// proves the delegation and the exit-to-verdict mapping, not mios-gen's
    /// own comparison, which its own tests own.
    #[cfg(unix)]
    fn globals_check_maps_native_exit_both_ways(check: &dyn Check) {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let rel = "tools/native/target/release/mios-gen";
        fs::create_dir_all(root.join("tools/native/target/release")).unwrap();
        fs::write(
            root.join(rel),
            "#!/bin/sh\n\
             if [ \"$#\" -ne 4 ] || [ \"$1\" != render-globals ] || [ \"$2\" != --check ] || [ \"$3\" != --root ]; then echo \"unexpected arguments: $*\" >&2; exit 64; fi\n\
             printf '%s\\n' \"$0\" > \"$4/.fake-ran\"\n\
             if [ -e \"$4/globals-drifted\" ]; then echo 'globals.ps1: MIOS_PORTS_X 1 != SSOT 2'; exit 1; fi\n\
             echo 'globals.ps1 up to date'\n",
        )
        .unwrap();
        let fixture_binary = root.join(rel);
        fs::set_permissions(&fixture_binary, fs::Permissions::from_mode(0o755)).unwrap();
        let mut ctx = DriftCtx::new(root.into(), false);
        ctx.tool_dir = Some(root.join("tools/native/target/release"));
        let verdict = check.run(&ctx);
        let selected = fs::read_to_string(root.join(".fake-ran")).unwrap_or_else(|error| {
            panic!(
                "fixture tool {} did not run: {verdict:?}: {error}",
                fixture_binary.display()
            )
        });
        assert_eq!(
            selected.trim(),
            fixture_binary.to_string_lossy(),
            "check must execute the exact fixture tool path"
        );
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("globals.ps1 up to date")),
            "{verdict:?}"
        );
        fs::write(root.join("globals-drifted"), "x\n").unwrap();
        let verdict = check.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("MIOS_PORTS_X 1 != SSOT 2")),
            "{verdict:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn globals_ports_maps_render_globals_check_exit_both_ways() {
        globals_check_maps_native_exit_both_ways(&GlobalsPortsCheck);
    }

    #[cfg(unix)]
    #[test]
    fn globals_image_parity_maps_render_globals_check_exit_both_ways() {
        globals_check_maps_native_exit_both_ways(&GlobalsImageParityCheck);
    }
}
