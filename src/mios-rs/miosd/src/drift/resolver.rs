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
        "Assert default image references in globals.sh and globals.ps1 equal mios.toml [image]"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict(globals_images(ctx))
    }
}

const GLOBALS_SH: &str = "automation/lib/globals.sh";
const GLOBALS_PS1: &str = "automation/lib/globals.ps1";
/// (resolver, name in the finding, pattern of its default, [image] key).
const GLOBALS_IMAGES: [(&str, &str, &str, &str); 6] = [
    (
        GLOBALS_SH,
        "MIOS_IMAGE_NAME",
        r"MIOS_IMAGE_NAME:=([^}]+)\}",
        "name",
    ),
    (
        GLOBALS_SH,
        "MIOS_BASE_IMAGE",
        r"MIOS_BASE_IMAGE:=([^}]+)\}",
        "base",
    ),
    (
        GLOBALS_SH,
        "MIOS_BIB_IMAGE",
        r"MIOS_BIB_IMAGE:=([^}]+)\}",
        "bib",
    ),
    (
        GLOBALS_PS1,
        "defaultImageName",
        r"\$defaultImageName\s*=\s*([^#\r\n]+)",
        "name",
    ),
    (
        GLOBALS_PS1,
        "MIOS_BASE_IMAGE",
        r"MIOS_BASE_IMAGE[^\r\n]+else\s*\{\s*([^}]+)\}",
        "base",
    ),
    (
        GLOBALS_PS1,
        "MIOS_BIB_IMAGE",
        r"MIOS_BIB_IMAGE[^\r\n]+else\s*\{\s*([^}]+)\}",
        "bib",
    ),
];

/// Reads the committed resolvers instead of re-rendering them: a renderer that stopped
/// emitting an image default would agree with its own output, and this must still fail.
fn globals_images(ctx: &DriftCtx) -> super::audit::Audit {
    let doc = super::audit::ssot(ctx)?;
    let mut errors = Vec::new();
    for path in [GLOBALS_SH, GLOBALS_PS1] {
        let file = path.rsplit('/').next().unwrap_or(path);
        let text = match super::audit::read(&ctx.root, path) {
            Ok(text) => text,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        for (_, name, pattern, key) in GLOBALS_IMAGES.iter().filter(|row| row.0 == path) {
            let want = super::audit::at(&doc, &format!("image.{key}"))?
                .as_str()
                .ok_or_else(|| format!("SSOT image.{key} must be a string"))?;
            let pattern = regex::Regex::new(pattern).map_err(|e| e.to_string())?;
            let found = pattern.captures(&text).and_then(|c| c.get(1));
            match found.map(|m| m.as_str().trim_matches(['"', '\'', ' '])) {
                Some(got) if got == want => {}
                Some(got) => {
                    let label = if *name == "defaultImageName" {
                        ""
                    } else {
                        "default "
                    };
                    errors.push(format!(
                        "{file} {label}{name}={got} != mios.toml [image].{key}={want}"
                    ));
                }
                None => {
                    let label = if *name == "defaultImageName" {
                        "$"
                    } else {
                        "default "
                    };
                    errors.push(format!("{file} is missing {label}{name} definition"));
                }
            }
        }
    }
    super::audit::finish(
        GLOBALS_IMAGES.len(),
        errors,
        "default image references in globals.sh and globals.ps1 equal mios.toml [image]",
    )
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

    /// The ports check delegates to `mios-gen render-globals --check`. A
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

    #[test]
    fn image_defaults_must_equal_the_ssot_in_both_resolvers(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir_all(root.join("usr/share/mios"))?;
        fs::create_dir_all(root.join("automation/lib"))?;
        let toml = "[image]\nname = \"r/os\"\nbase = \"r/base:1\"\nbib = \"r/bib:1\"\n";
        let sh = ": \"${MIOS_IMAGE_NAME:=r/os}\"\n: \"${MIOS_BASE_IMAGE:=r/base:1}\"\n: \"${MIOS_BIB_IMAGE:=r/bib:1}\"\n";
        let ps1 = "\u{feff}$script:MIOS_BASE_IMAGE = if ($env:MIOS_BASE_IMAGE) { $env:MIOS_BASE_IMAGE } else { 'r/base:1' }\r\n$script:MIOS_BIB_IMAGE = if ($env:MIOS_BIB_IMAGE) { $env:MIOS_BIB_IMAGE } else { 'r/bib:1' }\r\n$defaultImageName = 'r/os' # default\r\n";
        let ctx = DriftCtx::new(root.into(), false);
        let run = |toml: &str, sh: &str, ps1: &str| -> std::io::Result<Verdict> {
            fs::write(root.join("usr/share/mios/mios.toml"), toml)?;
            fs::write(root.join(GLOBALS_SH), sh)?;
            fs::write(root.join(GLOBALS_PS1), ps1)?;
            Ok(GlobalsImageParityCheck.run(&ctx))
        };
        let clean = run(toml, sh, ps1)?;
        assert!(matches!(clean, Verdict::Pass(_)), "{clean:?}");
        // Every default wrong, then every default gone: six findings each.
        let drifted = run(toml, &sh.replace("r/", "x/"), &ps1.replace("'r/", "'x/"))?;
        for want in [
            "globals.sh default MIOS_IMAGE_NAME=x/os != mios.toml [image].name=r/os",
            "globals.sh default MIOS_BASE_IMAGE=x/base:1 != mios.toml [image].base=r/base:1",
            "globals.sh default MIOS_BIB_IMAGE=x/bib:1 != mios.toml [image].bib=r/bib:1",
            "globals.ps1 defaultImageName=x/os != mios.toml [image].name=r/os",
            "globals.ps1 default MIOS_BASE_IMAGE=x/base:1 != mios.toml [image].base=r/base:1",
            "globals.ps1 default MIOS_BIB_IMAGE=x/bib:1 != mios.toml [image].bib=r/bib:1",
        ] {
            assert!(
                matches!(drifted, Verdict::Fail(ref t) if t.lines().any(|l| l == want)),
                "{want}: {drifted:?}"
            );
        }
        let gone = run(toml, "#\n", "#\r\n")?;
        assert!(
            matches!(gone, Verdict::Fail(ref t) if t.matches(" is missing ").count() == 6 && t.contains("globals.ps1 is missing $defaultImageName definition")),
            "{gone:?}"
        );
        let unset = run("[image]\nname = \"r/os\"\nbase = \"r/base:1\"\n", sh, ps1)?;
        assert!(
            matches!(unset, Verdict::Fail(ref t) if t.contains("image.bib is missing")),
            "{unset:?}"
        );
        run(toml, sh, ps1)?;
        fs::remove_file(root.join(GLOBALS_PS1))?;
        assert!(matches!(
            GlobalsImageParityCheck.run(&ctx),
            Verdict::Fail(_)
        ));
        Ok(())
    }
}
