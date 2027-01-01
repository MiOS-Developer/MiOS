// AI-hint: Planted faults for the checks of the drift gate that compare the names and values of mios.toml with their readers.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const NAMES: &str = "usr/share/mios/names.generated.txt";
const BASELINE: &str = "usr/share/mios/reference/env-baseline.txt";
const CENSUS: &str = "usr/share/mios/reference/namespace-census.tsv";
const STEMS: &str = "usr/share/mios/reference/alias-derivation.tsv";
const GLOBALS: &str = "automation/lib/globals.ps1";
const SYNC: &str = "usr/libexec/mios/system-sync-env.sh";
const UNIT: &str = "usr/lib/systemd/system/probe.service";
const GENERATED: &str = "tools/native/cases";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_alias_derivation_parity",
        base: Files(&[
            "tools/drift-checks.py",
            "tools/mios_tracked.py",
            "usr/lib/mios/mios_toml.py",
            STEMS,
        ]),
        setup: &[
            Write(SSOT, "[ports]\nagent_pipe = 1\n"),
            Write(NAMES, "ports.agent_pipe  MIOS_PORTS_AGENT_PIPE  MIOS_PORT_AGENT_PIPE,MIOS_AGENT_PIPE_PORT\n"),
        ],
        rows: &[
            (
                "a legacy name the registry lost",
                &[Swap(NAMES, ",MIOS_AGENT_PIPE_PORT", "")],
                &["ports.agent_pipe: registry ['MIOS_PORT_AGENT_PIPE'] != python get_aliases"],
            ),
            (
                "a setting the registry lacks",
                &[Append(SSOT, "[probe]\nkey = 1\n")],
                &["probe.key: absent from names.generated.txt"],
            ),
        ],
    },
    Fault {
        check: "check_namespace_bijection",
        base: Files(&[STEMS]),
        setup: &[Write(SSOT, "[namespace_bijection]\nallowed = [\"MIOS_A_B_C\"]\n[a]\nb_c = 1\n[a_b]\nc = 1\n")],
        rows: &[
            (
                "one name for two settings",
                &[Append(SSOT, "d_e = 1\n[a_b_d]\ne = 1\n")],
                &["MIOS_A_B_D_E is derived from a_b.d_e, a_b_d.e"],
            ),
            (
                "an exception nothing needs",
                &[Swap(SSOT, "b_c = 1", "x = 1")],
                &["allowlist entry MIOS_A_B_C no longer collides"],
            ),
        ],
    },
    Fault {
        check: "check_namespace_census",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[namespace_census]\nallow_orphans = []\n"),
            Write(BASELINE, "MIOS_PROBE=1\n"),
            Write("usr/share/mios/referenced_names.txt", "MIOS_PROBE\n"),
            Write(CENSUS, "MIOS_PROBE\tlive\n"),
        ],
        rows: &[
            (
                "a unit that reads a name nobody writes",
                &[Write(UNIT, "[Service]\nExecStart=/bin/x ${MIOS_NOBODY}\n")],
                &["new orphan consumer MIOS_NOBODY", "namespace census found a new orphan-consumer"],
            ),
            (
                "a name only its own test sets",
                &[
                    Write(UNIT, "[Service]\nExecStart=/bin/x ${MIOS_NOBODY}\n"),
                    Write("tests/run.sh", "MIOS_NOBODY=1 /bin/x\n"),
                    Write(SSOT, "[namespace_census]\nallow_orphans = []\n[drift.var_closure]\ntest_dirs = [\"tests\"]\n"),
                ],
                &["new orphan consumer MIOS_NOBODY"],
            ),
            (
                "a name that only a comment of the settings and a tests.rs give a value",
                &[
                    Write(UNIT, "[Service]\nExecStart=/bin/x ${MIOS_NOBODY}\n"),
                    Write("src/a/tests.rs", "fn a() {\n    c.env(\"MIOS_NOBODY\", \"1\");\n}\n"),
                    Write(SSOT, "[namespace_census]\nallow_orphans = []\n[unit]\ncomment_1 = \"Environment=MIOS_NOBODY=1\"\n[drift.var_closure]\ntest_file_globs = [\"tests.rs\"]\n"),
                ],
                &["new orphan consumer MIOS_NOBODY"],
            ),
        ],
    },
    Fault {
        check: "check_floated_env_backed",
        base: Files(&[]),
        setup: &[
            Write(BASELINE, "MIOS_PROBE=1\n"),
            Write(UNIT, "[Service]\nEnvironmentFile=-/etc/mios/install.env\nExecStart=/bin/x ${MIOS_PROBE}\n"),
        ],
        rows: &[
            (
                "a unit without the environment file",
                &[Write(UNIT, "[Service]\nExecStart=/bin/x ${MIOS_PROBE}\n")],
                &["usr/lib/systemd/system/probe.service floats MIOS_PROBE without EnvironmentFile="],
            ),
            (
                "a name the resolver does not know",
                &[Append(UNIT, "Environment=A=${MIOS_NOBODY}\n")],
                &["usr/lib/systemd/system/probe.service floats MIOS_NOBODY not produced by the resolver"],
            ),
        ],
    },
    Fault {
        check: "check_install_env_parity",
        base: Files(&[SYNC, "usr/lib/mios/userenv.sh"]),
        setup: &[Write(SSOT, "[identity]\nusername = \"a\"\nhostname = \"a\"\n[ai]\nendpoint = \"http://localhost:2/v1\"\nmodel = \"a\"\nembed_model = \"a\"\n")],
        rows: &[
            (
                "a value that is not the resolver's",
                &[Swap(
                    SYNC,
                    "        emit \"$_key\" \"$_value\" || return\n",
                    "        [[ \"$_key\" == MIOS_AI_ENDPOINT ]] && _value=http://localhost:1/v1\n        emit \"$_key\" \"$_value\" || return\n",
                )],
                &["MIOS_AI_ENDPOINT", "install.env is not a parser-safe projection of the resolved namespace"],
            ),
            (
                "a value with a space",
                &[Swap(SSOT, "hostname = \"a\"", "hostname = \"two words\"")],
                &["system-sync-env.sh --dry-run failed to render install.env"],
            ),
        ],
    },
    // A stand-in for PowerShell prints the constants file, so that this runs everywhere.
    Fault {
        check: "check_ps_env_parity",
        base: Files(&["usr/libexec/mios/mios-env-snapshot.ps1"]),
        setup: &[
            Env("PATH", "<root>/bin:/usr/local/bin:/usr/bin:/bin"),
            Program("bin/pwsh", "#!/bin/sh\nfor last; do :; done\ncat \"$last\"\n"),
            Write(GLOBALS, "MIOS_PROBE=1\nMIOS_KNOWN=1\n"),
            Write(BASELINE, "MIOS_PROBE=1\nMIOS_KNOWN=2\n"),
            Write("usr/share/mios/reference/ps-env-parity-known-drift.txt", "MIOS_KNOWN\n"),
        ],
        rows: &[
            (
                "another value on Windows",
                &[Swap(GLOBALS, "MIOS_PROBE=1", "MIOS_PROBE=3")],
                &["MIOS_PROBE: baseline='1' globals.ps1='3'", "globals.ps1 drifted from env-baseline.txt"],
            ),
            (
                "constants that cannot be read",
                &[Gone(GLOBALS)],
                &["check_ps_env_parity: mios-env-snapshot.ps1 failed"],
            ),
        ],
    },
    Fault {
        check: "check_cat_ssot",
        base: Files(&[]),
        setup: &[Write(
            SSOT,
            r#"[cat]
drivepath = "D"
medicatver = "1"
cache_path = "x"
models = "ai.bake_models"
[cat.repo_partition]
label = "R"
[cat.data_partition]
label = "S"
min_disk_gb = 1
[field]
drivepath = "D"
medicatver = "1"
cache_path = "x"
[ai]
bake_models = "m"
[colors]
canvas = "c"
"#,
        )],
        rows: &[
            (
                "a value that differs from its twin, and models that lead nowhere",
                &[Swap(SSOT, "[field]\ndrivepath = \"D\"", "[field]\ndrivepath = \"E\""), Swap(SSOT, "bake_models = \"m\"", "nothing = \"m\"")],
                &["[cat].drivepath differs from [field].drivepath", "[cat].models -> ai.bake_models does not resolve"],
            ),
            (
                "no such table",
                &[Write(SSOT, "[colors]\ncanvas = \"c\"\n")],
                &["check_cat_ssot: [cat] block missing"],
            ),
        ],
    },
    Fault {
        check: "check_migration_toggles",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[
            (
                "a switch that is on",
                &[Swap(SSOT, "\nuse_rust_version_check = false", "\nuse_rust_version_check = true")],
                &["inert toggle(s) not false: use_rust_version_check"],
            ),
            (
                "no such table",
                &[Write(SSOT, "[meta]\n")],
                &["[migration] table is missing"],
            ),
        ],
    },
    Fault {
        check: "check_internal_ports_distinct",
        base: Files(&[]),
        setup: &[Write(SSOT, "[ports]\ninner = 81\nouter = 80\n[ports.internal_pairs]\ninner = \"outer\"\n")],
        rows: &[
            (
                "an inner port equal to its published one",
                &[Swap(SSOT, "81", "80")],
                &["[ports].inner = 80 equals its published sibling outer"],
            ),
            (
                "no published port",
                &[Swap(SSOT, "outer = 80\n", "")],
                &["[ports].outer (published sibling of inner) is not defined"],
            ),
        ],
    },
    Fault {
        check: "check_hex_literal_leak",
        base: Files(&[]),
        setup: &[Write(SSOT, "[colors]\nprobe = \"#0a1b2c\"\n[security.hex_literal_allowlist]\nexempt_files = [\"^usr/\"]\n")],
        rows: &[
            (
                "a colour of the palette typed again",
                &[Write("page.css", "a { color: #0A1B2C }\n")],
                &["page.css:1: hardcoded palette colour #0A1B2C"],
            ),
            (
                "another colour",
                &[Write("page.css", "a { color: #0a1b2d }\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_no_tailnet_ip_literal",
        base: Files(&[]),
        setup: &[Write(SSOT, "[network]\nwin_tailscale_ip = \"100.64.0.7\"\n")],
        rows: &[
            (
                "an address nobody declares",
                &[Write("etc/probe.conf", "ip=100.64.0.8\n")],
                &["etc/probe.conf:1: tailnet literal 100.64.0.8"],
            ),
            (
                "the declared one, and one outside the tailnet",
                &[Write("etc/probe.conf", "ip=100.64.0.7\nip=100.200.0.8\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_phase_apply_class",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[build.phases]\nmax_unregistered = 0\nlist = [{ script = \"10-a.sh\", ordinal = \"10\", apply_class = \"universal\" }]\n"),
            Write("automation/10-a.sh", "#!/bin/bash\n# MIOS_APPLY_CLASS=universal\n"),
        ],
        rows: &[(
            "a script of another class",
            &[Swap("automation/10-a.sh", "universal", "containerfile")],
            &[
                "10-a.sh: header MIOS_APPLY_CLASS=containerfile disagrees with SSOT apply_class=universal",
                "phase apply_class script-vs-SSOT drift detected",
            ],
        )],
    },
    // A stand-in for cargo, whose test fails when the cases say so.
    Fault {
        check: "check_resolver_differential_proptest",
        base: Files(&[]),
        setup: &[
            Env("PATH", "<root>/bin:/usr/local/bin:/usr/bin:/bin"),
            Program("bin/cargo", "#!/bin/sh\n[ \"$*\" = 'test -q -p mios-resolver --test differential' ] && ! grep disagree cases\n"),
            Write("tools/native/Cargo.toml", ""),
            Write(GENERATED, "agree\n"),
        ],
        rows: &[(
            "resolvers that disagree",
            &[Write(GENERATED, "disagree on a.b\n")],
            &["disagree on a.b", "resolver differential proptest failed"],
        )],
    },
];

pub const CASES: &[Case] = &[(
    "check_db_ssot_export: a hand edit in the export, and a row that changed",
    || {
        const ROWS: &str = "rows.json";
        let rows = r#"[["identity", "username", "mios", 0], ["security", "secret_keys", {"keys": ["MIOS_PROBE_KEY"], "min_keys": 1}, 0]]"#;
        let setup: &[Do] = &[
            Write("usr/libexec/mios/mios-db-export", ""),
            Write(SSOT, ""),
            Env("MIOS_DB_EXPORT_FIXTURE", "<root>/rows.json"),
        ];
        let tree = Tree::new(&Files(&[]), &[setup])?;
        tree.put(ROWS, rows)?;
        let export = miosd("mios-db-export").env("MIOS_NATIVE_BIN_DIR", programs());
        let export = export
            .args(["export", "--out"])
            .args([tree.root().join(SSOT)]);
        export
            .args(["--fixture"])
            .args([tree.root().join(ROWS)])
            .ok()?;
        const CHECK: &str = "check_db_ssot_export";
        let clean = tree.gate(CHECK)?;
        assert_eq!(clean.code, 0, "{}", clean.out);
        let export = tree.text(SSOT);
        let red = |says: &[&str]| -> Check {
            let why = judge(&tree.gate(CHECK)?, &lines(&clean.out), 0, says);
            why.map_or(Ok(()), |why| Err(why.into()))
        };
        tree.put(SSOT, &export.replace("\"mios\"", "\"edited\""))?;
        red(&["DRIFT divergent", "identity.username"])?;
        tree.put(SSOT, &export)?;
        tree.put(ROWS, &rows.replace("\"mios\"", "\"other\""))?;
        red(&["DRIFT stale", "changed: identity.username"])
    },
)];
