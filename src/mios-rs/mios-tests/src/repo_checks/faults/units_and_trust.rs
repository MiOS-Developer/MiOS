// AI-hint: Planted faults for the checks of the drift gate on generated units, the trust lists and what the build fetches.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const UNIT: &str = "usr/lib/systemd/system/mios-probe.service";
const TRUST: &str = "etc/fapolicyd/trust.d/mios-native";
const TOOL: &str = "usr/libexec/mios/mios-probe";
const STEP: &str = "automation/12-get.sh";
const REPO: &str = "repos/probe.repo";
const LOCK: &str = "usr/share/mios/artifacts/sbom/constraints.lock";
/// Two units as the unit generator renders them.
const UNITS: Do = Write(
    SSOT,
    "[units.\"mios-probe.service\".Unit]\nDescription = \"probe\"\nConditionVirtualization = \"wsl\"\n",
);

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_fapolicyd_integrity",
        base: Files(&["usr/lib/fapolicyd/fapolicyd.conf"]),
        setup: &[],
        rows: &[
            (
                "files trusted by their size",
                &[Swap("usr/lib/fapolicyd/fapolicyd.conf", "integrity = sha256", "integrity = size")],
                &["check_fapolicyd_integrity: usr/lib/fapolicyd/fapolicyd.conf must set integrity = sha256"],
            ),
            (
                "an override in /etc",
                &[Write("etc/fapolicyd/fapolicyd.conf", "integrity = none\n")],
                &["check_fapolicyd_integrity: etc/fapolicyd/fapolicyd.conf must set integrity = sha256"],
            ),
            (
                "no settings",
                &[Gone("usr/lib/fapolicyd")],
                &["check_fapolicyd_integrity: neither fapolicyd.conf copy exists"],
            ),
        ],
    },
    Fault {
        check: "check_fapolicyd_native_trust",
        base: Files(&["usr/lib/fapolicyd/mios-native-trust-check.sh"]),
        setup: &[
            Write(SSOT, "[security.fapolicyd_trust]\nroots = [\"/usr/libexec\"]\n"),
            Program(TOOL, "\u{7f}ELF"),
            Write(TRUST, "/usr/libexec/mios/mios-probe 4 3bdbb4fe8397cd2b842430b39ccff01a8663c751945ef5e9a09e267fb8b1d359\n"),
        ],
        rows: &[
            (
                "a program that is not on the list",
                &[Write(TRUST, "/usr/libexec/mios/other 4 x\n")],
                &["fapolicyd denies at exec): /usr/libexec/mios/mios-probe"],
            ),
            (
                "a program that changed since",
                &[Program(TOOL, "\u{7f}ELF more")],
                &["fapolicyd denies at exec): /usr/libexec/mios/mios-probe"],
            ),
            (
                "a list that leaves the programs out",
                &[Write(SSOT, "[security.fapolicyd_trust]\nroots = [\"/usr/bin\"]\n")],
                &["[security.fapolicyd_trust].roots no longer covers /usr/libexec"],
            ),
        ],
    },
    Fault {
        check: "check_fetch_recorded",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[security.binary_fetch_exempt]\n\"20-page.sh\" = \"a page, no binary\"\n"),
            Write(STEP, "curl -o x https://example.invalid/x\nmios_record_resolved x 1\n"),
            Write("automation/20-page.sh", "wget https://example.invalid/page\n"),
        ],
        rows: &[
            (
                "a fetch nobody recorded",
                &[Write(STEP, "curl -o x https://example.invalid/x\n")],
                &["12-get.sh: fetches over the network with no record_version/mios_record_resolved"],
            ),
            (
                "an exemption without a reason",
                &[Swap(SSOT, "a page, no binary", "")],
                &["20-page.sh: exempt entry has no reason"],
            ),
        ],
    },
    Fault {
        check: "check_rpm_gpgcheck",
        base: Files(&[]),
        setup: &[
            Env("MIOS_REPO_DIR", "<root>/repos"),
            Write(SSOT, "[security.rpm]\ngpgcheck_allow = [\"known\"]\n"),
            Write(REPO, "[known]\ngpgcheck=0\n[probe]\ngpgcheck=1\n"),
        ],
        rows: &[(
            "a package source without signatures",
            &[Swap(REPO, "gpgcheck=1", "gpgcheck=0")],
            &["rpm-gpg policy violation: probe.repo[probe] gpgcheck=0"],
        )],
    },
    // A stand-in for the auditor, which finds what the lock file says.
    Fault {
        check: "check_pip_audit",
        base: Files(&[]),
        setup: &[
            Env("MIOS_PIP_AUDIT_BIN", "<root>/audit"),
            Program("audit", "#!/bin/sh\n! grep vulnerable \"$2\"\n"),
            Write(LOCK, "probe==1\n"),
        ],
        rows: &[(
            "a pin with a known hole",
            &[Append(LOCK, "vulnerable==1\n")],
            &["check_pip_audit: vulnerable==1"],
        )],
    },
    Fault {
        check: "check_bake_containerfile",
        base: Files(&["Containerfile"]),
        setup: &[],
        rows: &[
            (
                "warnings of the last lint are let through",
                &[Swap("Containerfile", " --fatal-warnings", "")],
                &["Containerfile does not end in `bootc container lint --fatal-warnings`"],
            ),
            (
                "the gate runs in the image build",
                &[Append("Containerfile", "RUN bash automation/98-drift-checks.sh\n")],
                &["Containerfile runs a source-tree drift-check/phase 97/98 in the bake"],
            ),
        ],
    },
    Fault {
        check: "check_condition_fidelity",
        base: Files(&[]),
        setup: &[UNITS, Write(UNIT, "[Unit]\nConditionVirtualization=wsl\n")],
        rows: &[(
            "a condition the settings lack, and one the unit lacks",
            &[Write(UNIT, "[Unit]\nConditionPathExists=/x\n")],
            &[
                "mios-probe.service: generated unit drops ConditionPathExists=/x",
                "mios-probe.service: generated unit adds ConditionVirtualization=wsl",
            ],
        )],
    },
    Fault {
        check: "check_exec_start_resolves",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[unit_projection]\nbuilt_libexec = [\"built\"]\n"),
            Program(TOOL, ""),
            Write(UNIT, "[Service]\nExecStart=/usr/libexec/mios/mios-probe\nExecStop=/usr/libexec/mios/built\n"),
        ],
        rows: &[
            (
                "a program that is gone",
                &[Gone(TOOL)],
                &["usr/lib/systemd/system/mios-probe.service:2 ExecStart=/usr/libexec/mios/mios-probe dangling"],
            ),
            (
                "a file that is no program",
                &[Gone(TOOL), Write(TOOL, "")],
                &["mios-probe.service:2 ExecStart=/usr/libexec/mios/mios-probe is not an executable file"],
            ),
        ],
    },
    Fault {
        check: "check_unit_port_float",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[ports]\nprobe = 8120\n[security.unit_port_float]\nmode = \"hard\"\n"),
            Write(UNIT, "[Service]\nExecStart=/bin/x http://localhost:${MIOS_PORT_PROBE}\n"),
        ],
        rows: &[(
            "a port written out",
            &[Swap(UNIT, "${MIOS_PORT_PROBE}", "8120")],
            &["usr/lib/systemd/system/mios-probe.service:2: bare port 8120 -- write it ${MIOS_PORT_*}"],
        )],
    },
    Fault {
        check: "check_unit_sandbox_floor",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[security.unit_sandbox]\nfloor = [\"NoNewPrivileges=true\"]\ndirs = [\"usr/lib/systemd/system\"]\nskip_types = [\"oneshot\"]\nbaseline = []\nmax_baseline = 0\n"),
            Write(UNIT, "[Service]\nNoNewPrivileges=yes\n"),
        ],
        rows: &[
            (
                "a service that may gain privileges",
                &[Write(UNIT, "[Service]\nNoNewPrivileges=no\n")],
                &["check_unit_sandbox_floor: mios-probe.service: below the sandbox floor, missing NoNewPrivileges=true"],
            ),
            (
                "an exception nothing needs",
                &[Swap(SSOT, "baseline = []", "baseline = [\"mios-probe.service\"]")],
                &["mios-probe.service: now meets the floor or is gone", "baseline has 1 entries, above max_baseline = 0"],
            ),
        ],
    },
];

const VERIFY: Fault = Fault {
    check: "check_units_verify",
    base: Files(&[]),
    setup: &[
        Env("MIOS_DRIFT_REQUIRE_TOOLS", "1"),
        Write(SSOT, "[drift.units_verify]\nignore = []\nexternal_units = [\"sysinit.target\", \"basic.target\", \"shutdown.target\"]\n"),
        Program("usr/bin/probe", "#!/bin/sh\n"),
        // systemd names only the first missing unit it meets, so there must be no other.
        Write(UNIT, "[Unit]\nDescription=probe\nDefaultDependencies=no\n[Service]\nExecStart=/usr/bin/probe\n"),
    ],
    rows: &[
        (
            "a setting systemd does not know",
            &[Append(UNIT, "BogusDirective=1\n")],
            &["systemd-analyze verify reported structural problems", "BogusDirective"],
        ),
        (
            "a unit that needs one nobody ships",
            &[Swap(UNIT, "Description=probe", "Requires=planted.service")],
            &["planted.service"],
        ),
    ],
};

pub const CASES: &[Case] = &[
    (
        "check_units_verify: an unknown setting and a unit that is not there",
        || {
            if !installed("systemd-analyze") {
                return skip("systemd-analyze is not installed");
            }
            run_fault(&VERIFY)
        },
    ),
    ("check_units_generated: a unit edited by hand", || {
        after_render(
            "check_units_generated",
            &[],
            |tree| {
                tree.put(
                    SSOT,
                    "[units.'mios-probe.service'.Service]\nExecStart = '/bin/true'\n[unit_projection]\nmax_drift = 0\nmax_undeclared = 0\nmax_undeclared_user = 0\ndrift = []\n",
                )?;
                let make = native("mios-unit-gen").env("MIOS_NATIVE_BIN_DIR", programs());
                make.args(["--write", "--root"])
                    .args([tree.root()])
                    .ok()
                    .map(|_| ())
            },
            &[
                (
                    "another program",
                    &[Swap(UNIT, "/bin/true", "/bin/false")],
                    &["check_units_generated: ", "mios-probe.service"],
                ),
                (
                    "a second copy that differs",
                    &[
                        Write("usr/share/mios/systemd/x.service", "[Unit]\n"),
                        Write("usr/lib/systemd/user/x.service", "[Unit]\n\n"),
                    ],
                    &["usr/lib/systemd/user/x.service differs from usr/share/mios/systemd/x.service"],
                ),
                (
                    "a second copy that is the same",
                    &[
                        Write("usr/share/mios/systemd/x.service", "[Unit]\n"),
                        Write("usr/lib/systemd/user/x.service", "[Unit]\n"),
                    ],
                    &[],
                ),
            ],
        )
    }),
];
