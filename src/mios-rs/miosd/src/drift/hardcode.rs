// AI-hint: Hardcode linting with anchored allowlist for miosd drift runner.
// AI-related: usr/libexec/mios/mios-hardcode-lint, usr/share/mios/mios.toml

use super::{Check, DriftCtx, Verdict};

pub struct HardcodeLintCheck;
impl Check for HardcodeLintCheck {
    fn id(&self) -> &'static str {
        "check_no_hardcode"
    }
    fn describe(&self) -> &'static str {
        "Assert no un-exempted IP, port, or secret hardcodes exist in codebase"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-hardcode-lint", &[])
    }
}

pub struct HardcodeVersionCheck;
impl Check for HardcodeVersionCheck {
    fn id(&self) -> &'static str {
        "check_no_hardcode_version"
    }
    fn describe(&self) -> &'static str {
        "Assert no hardcoded Fedora version literals exist outside SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-gate", &["version-literals-ssot"])
    }
}

pub struct HardcodedSSOTLiteralCheck;
impl Check for HardcodedSSOTLiteralCheck {
    fn id(&self) -> &'static str {
        "check_no_hardcoded_ssot_literal"
    }
    fn describe(&self) -> &'static str {
        "Assert no hardcoded version literals exist in SSOT files"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict((|| {
            let pattern = regex::Regex::new(r"fedora-[0-9]{2}|stable:/v[0-9]+\.[0-9]+")
                .map_err(|e| e.to_string())?;
            super::audit::scan(
                ctx,
                &["automation", "usr/share/mios", "usr/share/containers"],
                |path| {
                    path.ends_with("98-drift-checks.sh")
                        || path.ends_with("mios.toml")
                        || path.ends_with(".repo")
                        || ["/reference/", "/artifacts/", "/configurator/", "/.claude/"]
                            .iter()
                            .any(|part| path.contains(part))
                },
                |line| {
                    pattern.is_match(line)
                        && !["fedora-$", "fedora-%", "$MIOS_", "$FEDORA_", "mios.toml"]
                            .iter()
                            .any(|exempt| line.contains(exempt))
                },
                "hardcoded SSOT version literal",
                "Fedora/Kubernetes source version literal scan",
            )
        })())
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::super::audit::table::{self, Plant::*};
    use super::*;

    #[test]
    fn each_check_reports_exactly_what_its_tree_deserves() {
        const FEDORA: &str = concat!("fed", "ora-99");
        const KUBERNETES: &str = concat!("sta", "ble:/v1.30");
        let mut wrong = Vec::new();
        for (check, tool, args) in [
            (
                &HardcodeLintCheck as &dyn Check,
                "tools/mios-hardcode-lint",
                ": --root /",
            ),
            (
                &HardcodeVersionCheck,
                "tools/mios-gate",
                ": version-literals-ssot --root /",
            ),
        ] {
            let absent = format!("required native {} unavailable", &tool[6..]);
            wrong.extend(table::run(
                check,
                &[],
                &[
                    ("the tool passes", &[Link(tool, "/bin/echo")], Ok(args)),
                    (
                        "the tool fails",
                        &[Link(tool, "/bin/false")],
                        Err(&["exit status: 1"]),
                    ),
                    ("the tool is absent", &[], Err(&[&absent])),
                ],
            ));
        }
        let tree = [
            ("automation/x.sh", "echo ok\n"),
            ("usr/share/mios/x.sh", "echo ok\n"),
            ("usr/share/containers/x.container", "[Container]\n"),
        ];
        let found = "hardcoded SSOT version literal";
        let exempt = format!("{FEDORA} $MIOS_X\n{FEDORA} $FEDORA_X\n{FEDORA} mios.toml\nfedora-$V fedora-%s {FEDORA}\n");
        let second_line = format!("ok\nimage: {FEDORA}\n");
        let latin1 = [b"caf\xe9 ", FEDORA.as_bytes()].concat();
        let binary = [b"\0", FEDORA.as_bytes()].concat();
        wrong.extend(table::run(
            &HardcodedSSOTLiteralCheck,
            &tree,
            &[
                ("clean", &[], Ok("scan: 3 subject(s) examined")),
                (
                    "a literal in each directory",
                    &[
                        Put("automation/x.sh", &second_line),
                        Put("usr/share/mios/x.sh", KUBERNETES),
                        Put("usr/share/containers/x.container", FEDORA),
                    ],
                    Err(&[
                        &format!("automation/x.sh:2: {found}"),
                        &format!("usr/share/mios/x.sh:1: {found}"),
                        &format!("usr/share/containers/x.container:1: {found}"),
                    ]),
                ),
                (
                    "lines that take the value from the SSOT",
                    &[Put("automation/x.sh", &exempt)],
                    Ok("3 subject"),
                ),
                (
                    "files that may hold literals",
                    &[
                        Put("automation/98-drift-checks.sh", FEDORA),
                        Put("usr/share/mios/mios.toml", FEDORA),
                        Put("usr/share/mios/a.repo", FEDORA),
                        Put("usr/share/mios/reference/a", FEDORA),
                        Put("usr/share/mios/artifacts/a", FEDORA),
                        Put("usr/share/mios/configurator/a", FEDORA),
                        Put("usr/share/mios/.claude/a", FEDORA),
                    ],
                    Ok("3 subject"),
                ),
                (
                    "text that is not UTF-8 is still read",
                    &[Raw("automation/x.sh", &latin1)],
                    Err(&["automation/x.sh:1: "]),
                ),
                (
                    "a binary is no subject",
                    &[Raw("automation/x.sh", &binary)],
                    Ok("2 subject"),
                ),
                (
                    "zero-byte files are no subjects",
                    &[
                        Put("automation/x.sh", ""),
                        Put("usr/share/mios/x.sh", ""),
                        Put("usr/share/containers/x.container", ""),
                    ],
                    Err(&["no subjects examined"]),
                ),
                (
                    "a directory is gone",
                    &[Drop("usr/share/containers")],
                    Err(&["required source directory usr/share/containers is missing"]),
                ),
            ],
        ));
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
