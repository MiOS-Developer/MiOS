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

#[cfg(all(test, unix))]
mod tests {
    use super::super::regen::testkit::{run_rows, Edit, Misses};
    use super::*;

    #[test]
    fn userenv_twins_must_both_exist_and_match_byte_for_byte() {
        const BODY: &str =
            "#!/bin/bash\n: \"${MIOS_PORTS_HERMES:=8720}\"\nexport MIOS_PORTS_HERMES\n";
        const EMPTY: &str =
            "[FAIL] tools/lib/userenv.sh is empty (0 bytes), so parity is unverifiable";
        let drifted = |line: usize, bytes: usize| {
            format!("[FAIL] usr/lib/mios/userenv.sh:{line}: drifted from the authoritative tools/lib/userenv.sh ({bytes} vs {} bytes; 59-tools.sh installs the authoritative copy) -- resync: cp tools/lib/userenv.sh usr/lib/mios/userenv.sh", BODY.len())
        };
        run_rows(
            &ResolverParityCheck,
            &[(USERENV_AUTHORITATIVE, Some(BODY)), (USERENV_SHIPPED, Some(BODY))],
            &[
                ("identical twins", &[],
                 &format!("[PASS] usr/lib/mios/userenv.sh matches authoritative tools/lib/userenv.sh ({} bytes)", BODY.len())),
                ("both missing", &[(USERENV_AUTHORITATIVE, None), (USERENV_SHIPPED, None)],
                 "[FAIL] userenv.sh twin missing, so parity is unverifiable: tools/lib/userenv.sh: OS ERROR; usr/lib/mios/userenv.sh: OS ERROR"),
                ("shipped twin missing", &[(USERENV_SHIPPED, None)],
                 "[FAIL] userenv.sh twin missing, so parity is unverifiable: usr/lib/mios/userenv.sh: OS ERROR"),
                ("authoritative twin missing", &[(USERENV_AUTHORITATIVE, None)],
                 "[FAIL] userenv.sh twin missing, so parity is unverifiable: tools/lib/userenv.sh: OS ERROR"),
                ("one value drifted", &[(USERENV_SHIPPED, Some(&BODY.replace("8720", "8642")))],
                 &drifted(2, BODY.len())),
                ("shipped twin with other line endings", &[(USERENV_SHIPPED, Some(&BODY.replace('\n', "\r\n")))],
                 &drifted(1, BODY.len() + 3)),
                ("line added to the shipped twin", &[(USERENV_SHIPPED, Some(&format!("{BODY}echo extra\n")))],
                 &drifted(4, BODY.len() + 11)),
                ("two empty twins", &[(USERENV_AUTHORITATIVE, Some("")), (USERENV_SHIPPED, Some(""))], EMPTY),
                ("authoritative twin emptied", &[(USERENV_AUTHORITATIVE, Some(""))], EMPTY),
            ],
        );
    }

    /// The ports check delegates to `mios-gen render-globals --check`: these
    /// rows prove the argv, the exact tool path and the exit-to-verdict mapping
    /// in both directions. The generator's own tests own its comparison.
    #[test]
    fn globals_ports_and_images_must_equal_the_ssot() {
        const GEN: &str = "stubs/mios-gen";
        let mut misses = Misses::default();
        const PORTS: &[Edit] = &[(GEN, Some("#!/bin/sh\n\
             if [ \"$#\" -ne 4 ] || [ \"$1 $2 $3\" != 'render-globals --check --root' ]; then echo \"unexpected arguments: $*\" >&2; exit 64; fi\n\
             if [ -e \"$4/globals-drifted\" ]; then echo 'globals.ps1: MIOS_PORTS_X 1 != SSOT 2'; exit 1; fi\n\
             echo \"globals.ps1 up to date, says $0\"\n"))];
        misses.run(&GlobalsPortsCheck, PORTS, &[
            ("generator agrees", &[],
             r#"[PASS] native mios-gen ["render-globals", "--check"] exit 0: globals.ps1 up to date, says ROOT/stubs/mios-gen"#),
            ("generator reports drift", &[("globals-drifted", Some("x\n"))],
             "[FAIL] mios-gen [\"render-globals\", \"--check\"] exit status: 1: globals.ps1: MIOS_PORTS_X 1 != SSOT 2\n"),
            ("generator missing", &[(GEN, None)],
             "[FAIL] required native mios-gen unavailable; install the SSOT release catalog"),
        ]);

        const TOML: &str = "usr/share/mios/mios.toml";
        const SSOT: &str = "[image]\nname = \"r/os\"\nbase = \"r/base:1\"\nbib = \"r/bib:1\"\n";
        const SH: &str = ": \"${MIOS_IMAGE_NAME:=r/os}\"\n: \"${MIOS_BASE_IMAGE:=r/base:1}\"\n: \"${MIOS_BIB_IMAGE:=r/bib:1}\"\n";
        const PS1: &str = "\u{feff}$script:MIOS_BASE_IMAGE = if ($env:MIOS_BASE_IMAGE) { $env:MIOS_BASE_IMAGE } else { 'r/base:1' }\r\n$script:MIOS_BIB_IMAGE = if ($env:MIOS_BIB_IMAGE) { $env:MIOS_BIB_IMAGE } else { 'r/bib:1' }\r\n$defaultImageName = 'r/os' # default\r\n";
        misses.run(&GlobalsImageParityCheck, &[(TOML, Some(SSOT)), (GLOBALS_SH, Some(SH)), (GLOBALS_PS1, Some(PS1))], &[
            ("every default equals the SSOT", &[],
             "[PASS] default image references in globals.sh and globals.ps1 equal mios.toml [image]: 6 subject(s) examined"),
            ("every default wrong",
             &[(GLOBALS_SH, Some(&SH.replace("r/", "x/"))), (GLOBALS_PS1, Some(&PS1.replace("'r/", "'x/")))],
             "[FAIL] globals.sh default MIOS_IMAGE_NAME=x/os != mios.toml [image].name=r/os\n\
              globals.sh default MIOS_BASE_IMAGE=x/base:1 != mios.toml [image].base=r/base:1\n\
              globals.sh default MIOS_BIB_IMAGE=x/bib:1 != mios.toml [image].bib=r/bib:1\n\
              globals.ps1 defaultImageName=x/os != mios.toml [image].name=r/os\n\
              globals.ps1 default MIOS_BASE_IMAGE=x/base:1 != mios.toml [image].base=r/base:1\n\
              globals.ps1 default MIOS_BIB_IMAGE=x/bib:1 != mios.toml [image].bib=r/bib:1"),
            ("every default gone", &[(GLOBALS_SH, Some("#\n")), (GLOBALS_PS1, Some("#\r\n"))],
             "[FAIL] globals.sh is missing default MIOS_IMAGE_NAME definition\n\
              globals.sh is missing default MIOS_BASE_IMAGE definition\n\
              globals.sh is missing default MIOS_BIB_IMAGE definition\n\
              globals.ps1 is missing $defaultImageName definition\n\
              globals.ps1 is missing default MIOS_BASE_IMAGE definition\n\
              globals.ps1 is missing default MIOS_BIB_IMAGE definition"),
            ("SSOT key unset", &[(TOML, Some(&SSOT.replace("bib = \"r/bib:1\"\n", "")))],
             "[FAIL] SSOT image.bib is missing"),
            ("SSOT missing", &[(TOML, None)], "[FAIL] usr/share/mios/mios.toml: OS ERROR"),
            ("one resolver missing", &[(GLOBALS_PS1, None)], "[FAIL] automation/lib/globals.ps1: OS ERROR"),
        ]);
        misses.finish();
    }
}
