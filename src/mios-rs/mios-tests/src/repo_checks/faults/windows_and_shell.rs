// AI-hint: Planted faults for the checks of the drift gate on windows and shell.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const COMPOSEFS: &str = "usr/lib/ostree/prepare-root.conf";
const PTP: &str = "usr/libexec/mios/mios-chrony-ptp-dropin";
const PWSH: &[&str] = &[
    "automation/lint-powershell.sh",
    "automation/lint-ps-analyzer.sh",
    "automation/lib/globals.sh",
    "mios-build-local.ps1",
];
const VERB: &str = "usr/libexec/mios/automation/mios-probe-eval";
const SQL: &str = "usr/libexec/mios/mios-probe-sql";
/// The programs of the tree's own bin before the system's.
const STAND_INS: Do = Env("PATH", "<root>/bin:/usr/local/bin:/usr/bin:/bin");
const SHELLCHECK: &str = "bin/shellcheck";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_ps_redirectors",
        base: Files(&["mios-build-local.ps1"]),
        setup: &[],
        rows: &[
            (
                "a redirector over its line budget",
                &[Append("mios-build-local.ps1", "\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n")],
                &["VIOLATION: check_ps_redirectors: Redirector mios-build-local.ps1 exceeds max line budget"],
            ),
        ],
    },
    // A stand-in for the interpreter, so that this runs everywhere; the real one is in CASES.
    Fault {
        check: "check_powershell_parse",
        base: Files(PWSH),
        setup: &[
            STAND_INS,
            Program(
                "bin/pwsh",
                r#"#!/usr/bin/env python3
import json, os
files = json.loads(os.environ["GATE_INPUTS_JSON"])
kind = "PSSA" if os.environ["GATE_ANALYZE"] == "1" else "PARSE"
found = [f"{kind}_ERROR: {f}:1:1: planted" for f in files if f"broken for {kind}" in open(f).read()]
print(json.dumps({"checked": len(files), "findings": found}))
"#,
            ),
        ],
        rows: &[
            (
                "a script that does not parse",
                &[Write("automation/probe.ps1", "# broken for PARSE\n")],
                &[
                    "PARSE_ERROR: <root>/automation/probe.ps1:1:1: planted",
                    "PowerShell AST parse check failed (lint-powershell.sh)",
                ],
            ),
            (
                "a script the analyzer refuses",
                &[Write("automation/probe.ps1", "# broken for PSSA\n")],
                &[
                    "PSSA_ERROR: <root>/automation/probe.ps1:1:1: planted",
                    "PSScriptAnalyzer Error-severity check failed (exit 1)",
                ],
            ),
        ],
    },
    Fault {
        check: "check_ps_encoding_and_bom",
        base: Files(&["mios-build-local.ps1"]),
        setup: &[],
        rows: &[
            (
                "other characters without a byte-order mark",
                &[Write("tests/probe.ps1", "Write-Host \"run \u{2500}\u{2500} done\"\n")],
                &["tests/probe.ps1 holds non-ASCII but has no UTF-8 BOM"],
            ),
            (
                "a byte-order mark on a script that is piped to iex",
                &[Write("x.ps1", "\u{feff}# Designed for: irm https://example.invalid/x.ps1 | iex\nparam([string]$A = \"a\")\n")],
                &["x.ps1 is an irm|iex entry point"],
            ),
            (
                "a piped script in plain ASCII",
                &[Write("x.ps1", "# Designed for: irm https://example.invalid/x.ps1 | iex\nparam([string]$A = \"a\")\n")],
                &[],
            ),
        ],
    },
    // The clean run has no shellcheck: a warning, not a failure, unless the tools are required.
    Fault {
        check: "check_shellcheck",
        base: Files(&["automation/lint-shell.sh", "automation/lib/globals.sh", SSOT]),
        setup: &[STAND_INS, Program(SHELLCHECK, "#!/bin/sh\nexit 127\n")],
        rows: &[
            (
                "no shellcheck where the tools are required",
                &[Env("MIOS_DRIFT_REQUIRE_TOOLS", "1")],
                &["VIOLATION: check_shellcheck: shell-lint failed (exit 2)"],
            ),
            (
                "a finding of shellcheck",
                &[Program(SHELLCHECK, "#!/bin/sh\necho planted finding\nexit 1\n")],
                &[
                    "error: planted finding",
                    "VIOLATION: check_shellcheck: shell-lint failed (exit 1)",
                ],
            ),
        ],
    },
    Fault {
        check: "check_cli_eval_safety",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "an eval in a subfolder",
                &[Program(VERB, "#!/bin/bash\neval \"$1\"\n")],
                &["usr/libexec/mios/automation/mios-probe-eval:2: eval in a shell verb backend"],
            ),
            (
                "a review that is not directly above the eval",
                &[Program(VERB, concat!("#!/bin/bash\n# TD-1: eval-safe, ", "input=probe, not agent-controlled\n\neval \"$1\"\n"))],
                &["usr/libexec/mios/automation/mios-probe-eval:4: eval in a shell verb backend"],
            ),
            (
                "a reviewed eval",
                &[Program(VERB, concat!("#!/bin/bash\n# TD-1: eval-safe, ", "input=probe, not agent-controlled\neval \"$1\"\n"))],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_header_comment_syntax",
        base: Files(&["usr/lib/systemd/system/mios-agent-pipe.service"]),
        setup: &[],
        rows: &[(
            "a C comment in a unit",
            &[Append("usr/lib/systemd/system/mios-agent-pipe.service", concat!("/", "* AI-doc: probe */\n"))],
            &["usr/lib/systemd/system/mios-agent-pipe.service carries a C-style AI header"],
        )],
    },
    Fault {
        check: "check_cli_sql_safety",
        base: Files(&["usr/libexec/mios/mios-chrony-ptp-dropin"]),
        setup: &[],
        rows: &[
            (
                "SQL escaped by hand",
                &[Write(SQL, concat!("#!/usr/bin/env python3\nq = _pg", "esc(name)\n"))],
                &["usr/libexec/mios/mios-probe-sql (legacy DB transport or escaping)"],
            ),
            (
                "a name put into SQL unchecked",
                &[Write(SQL, concat!("#!/usr/bin/env python3\ncur.exe", "cute(f\"SELECT * FROM {table}\")\n"))],
                &["usr/libexec/mios/mios-probe-sql (unwhitelisted f-string SQL interpolation"],
            ),
        ],
    },
    Fault {
        check: "check_github_slug_casing",
        base: Whole,
        setup: &[],
        rows: &[(
            "an owner in capitals",
            &[Write("tests/probe.txt", concat!("curl https://raw.githubusercontent.com/", "MiOS-DEVELOPER/mios-bootstrap/main/bootstrap.ps1\n"))],
            &["MiOS org slug is not the canonical 'mios-developer': tests/probe.txt:1:"],
        )],
    },
    Fault {
        check: "check_bootc_install_projection",
        base: Files(&[
            SSOT,
            "usr/lib/bootc/install/00-mios.toml",
            "usr/lib/image-builder/bootc/disk.yaml",
            "usr/lib/repart.d/50-root.conf",
        ]),
        setup: &[],
        rows: &[(
            "another root file system",
            &[Swap("usr/lib/bootc/install/00-mios.toml", "root-fs-type = \"ext4\"", "root-fs-type = \"xfs\"")],
            &["usr/lib/bootc/install/00-mios.toml:", "drifted from SSOT"],
        )],
    },
    Fault {
        check: "check_ipa_enroll_projection",
        base: Files(&[
            SSOT,
            "tools/lib/miosd.sh",
            "usr/libexec/mios/mios-dotfiles-render",
            "usr/share/mios/theme/templates/ipa-enroll.env.tmpl",
            "etc/mios/ipa-enroll.env",
        ]),
        setup: &[],
        rows: &[(
            "a second realm",
            &[Append("etc/mios/ipa-enroll.env", "MIOS_IPA_REALM=\"MUTATED.REALM\"\n")],
            &["etc/mios/ipa-enroll.env drifted from SSOT projection (line 10: committed='MIOS_IPA_REALM=\"MUTATED.REALM\"'"],
        )],
    },
    Fault {
        check: "check_uki_cmdline_projection",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a drop-in that is not TOML",
                &[Write("usr/lib/bootc/kargs.d/99-probe.toml", "kargs = [ unclosed\n")],
                &["1 | kargs = [ unclosed", "invalid array"],
            ),
            (
                "an argument from nowhere",
                &[Append("usr/lib/kernel/cmdline", "mutated_bogus_karg=1\n")],
                &["usr/lib/kernel/cmdline: drifted"],
            ),
        ],
    },
    Fault {
        check: "check_cockpit_projection",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "another setting in cockpit.conf",
                &[Append("etc/cockpit/cockpit.conf", "AllowUnencrypted = false\n")],
                &["etc/cockpit/cockpit.conf drifted from SSOT projection (line 9: committed='AllowUnencrypted = false'"],
            ),
            (
                "a unit without a place in the preset",
                &[Swap(SSOT, "  \"mios-podman-gc.timer\",\n", "")],
                &["preset-roster: ", "[units.\"mios-podman-gc.timer\"].enable is set but [presets.system].order omits it"],
            ),
        ],
    },
    Fault {
        check: "check_composefs_projection",
        base: Files(&[
            SSOT,
            COMPOSEFS,
            "automation/77-composefs-verity.sh",
            "automation/lib/common.sh",
            "automation/lib/masking.sh",
            "automation/lib/paths.sh",
            "automation/lib/globals.sh",
            "automation/lib/packages.sh",
            "automation/lib/mios-toml-scalar.sh",
        ]),
        setup: &[],
        rows: &[
            (
                "composefs switched off by hand",
                &[Write(COMPOSEFS, "[composefs]\nenabled = off\n")],
                &["usr/lib/ostree/prepare-root.conf is out of sync with [security].composefs_mode SSOT"],
            ),
            (
                "another mode in the settings",
                &[Swap(SSOT, "\ncomposefs_mode = \"verity\"", "\ncomposefs_mode = \"yes\"")],
                &["usr/lib/ostree/prepare-root.conf is out of sync with [security].composefs_mode SSOT"],
            ),
        ],
    },
    Fault {
        check: "check_chrony_ptp_dropin",
        base: Files(&[
            SSOT,
            PTP,
            "usr/lib/systemd/system/mios-chrony-ptp.service",
            "etc/chrony.conf",
        ]),
        setup: &[],
        rows: &[
            (
                "a syntax error after the last line",
                &[Append(PTP, "syntax error ((((\n")],
                &["mios-chrony-ptp-dropin is not valid bash: ", "syntax error near unexpected token `('"],
            ),
            (
                "a helper that trusts every clock",
                &[Swap(PTP, "if ! is_hypervisor_clock \"$name\"; then", "if false; then")],
                &["mios-chrony-ptp-dropin made a bare-metal NIC PHC the preferred, trusted refclock"],
            ),
        ],
    },
    Fault {
        check: "check_chrony_projection",
        base: Files(&[SSOT, "etc/chrony.conf"]),
        setup: &[],
        rows: &[(
            "a time server from nowhere",
            &[Append("etc/chrony.conf", "Server 199.99.99.99 iburst\n")],
            &["-Server 199.99.99.99 iburst", "Rendered NTP config does not match committed etc/chrony.conf"],
        )],
    },
    Fault {
        check: "check_nut_projection",
        base: Files(&[
            SSOT,
            "usr/lib/systemd/system-preset/90-mios.preset",
            "etc/ups/nut.conf",
            "etc/ups/ups.conf",
            "etc/ups/upsd.conf",
            "etc/ups/upsmon.conf",
        ]),
        setup: &[],
        rows: &[(
            "a driver from nowhere",
            &[Append("etc/ups/ups.conf", "Driver = bogus\n")],
            &["etc/ups drifted from mios.toml -- re-run 43-nut-render.sh: ups.conf", "etc/ups/ drifted from the mios.toml [power.ups] projection"],
        )],
    },
];

pub const CASES: &[Case] = &[(
    "check_powershell_parse: a script the real interpreter cannot parse",
    || {
        if !installed("pwsh") {
            return skip("pwsh is not installed");
        }
        let quiet = Env("MIOS_DRIFT_POWERSHELL_ANALYZER", "false");
        let setup: &[Do] = &[quiet];
        let clean = Tree::new(&Files(PWSH), &[setup])?.gate("check_powershell_parse")?;
        assert_eq!(clean.code, 0, "{}", clean.out);
        let broken = Write("automation/probe.ps1", "function Broken {\n");
        let done = Tree::new(&Files(PWSH), &[setup, &[broken]])?.gate("check_powershell_parse")?;
        assert_ne!(done.code, 0, "{}", done.out);
        has(
            &done.out,
            &["PARSE_ERROR: <root>/automation/probe.ps1:1:17: MissingEndCurlyBrace"],
        )
    },
)];
