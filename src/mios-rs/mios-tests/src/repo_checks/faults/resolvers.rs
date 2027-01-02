// AI-hint: Planted faults for the checks of the drift gate on resolvers.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const TRACKED: &str = "tools/mios_tracked.py";
const USERENV: &str = "usr/lib/mios/userenv.sh";
const PYTHON: &str = "usr/lib/mios/mios_toml.py";
const PORT_NAMES: &str = "usr/share/mios/reference/alias-derivation.tsv";
const SNAPSHOT: &str = "usr/libexec/mios/mios-env-snapshot";
const GLOBALS_SH: &str = "automation/lib/globals.sh";
const GLOBALS_PS1: &str = "automation/lib/globals.ps1";
const ALIASES: &str = "usr/share/mios/reference/value-aliases.tsv";
const DUPLICATES: &str = "usr/share/mios/reference/value-dup-baseline.tsv";
const CLOSURE: &str = "usr/share/mios/reference/var-closure-baseline.tsv";
const NO_RESOLVER: Do = Env("MIOS_NATIVE_BIN_DIR", "<root>/nowhere");
const RESOLVER_MISSING: &str = "configured resolver is missing or not executable: <root>/nowhere";
const READS_PROBE: &str = "#!/usr/bin/env bash\necho \"${MIOS_NEVER_EMITTED_PROBE}\"\n";
const NOT_EMITTED: &str =
    "probe.sh:2: MIOS_NEVER_EMITTED_PROBE referenced but not emitted or on closure ledger";
const AGENT_PIPE: &str = "usr/lib/mios/agent-pipe/ok.py";
const PIPE_PROBE: &str = "usr/lib/mios/agent-pipe/mios_probe.py";
const RAW_OPEN: &str = "fh = open(\"/usr/share/mios/mios.toml\", \"rb\")\n";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_resolver_twin_equivalence",
        base: Files(&["tools/drift-checks.py", TRACKED, USERENV, PYTHON, PORT_NAMES, SSOT]),
        setup: &[],
        rows: &[(
            "a name only userenv.sh exports",
            &[Append(USERENV, "export MIOS_AI_TEST_TEMP=\"invalid-drift-val\"\n")],
            &["Unexpected Var MIOS_AI_TEST_TEMP: Bash resolved 'invalid-drift-val', Toml has no entry"],
        )],
    },
    Fault {
        check: "check_resolver_differential_parity",
        base: Files(&["tools/drift-checks.py", TRACKED, PYTHON, PORT_NAMES, SSOT]),
        setup: &[Env("MIOS_DRIFT_REQUIRE_TOOLS", "1")],
        rows: &[
            ("no resolver where one is configured", &[NO_RESOLVER], &[RESOLVER_MISSING]),
            (
                "a name only the Python resolver exports",
                &[Append(PYTHON, "\n_real = emit_exports\ndef emit_exports(*a, **k):\n    return {**_real(*a, **k), 'MIOS_DRIFTED': '1'}\n")],
                &["key divergence 1 vs ceiling 0: ['MIOS_DRIFTED']"],
            ),
        ],
    },
    Fault {
        check: "check_resolver_twin_parity",
        base: Files(&[USERENV, PYTHON, PORT_NAMES]),
        setup: &[],
        rows: &[
            (
                "a machine without python when every tool is required",
                &[
                    Link("bin/bash", "/usr/bin/bash"),
                    Link("bin/cat", "/usr/bin/cat"),
                    Link("bin/dirname", "/usr/bin/dirname"),
                    Link("bin/git", "/usr/bin/git"),
                    Link("bin/grep", "/usr/bin/grep"),
                    Link("bin/mktemp", "/usr/bin/mktemp"),
                    Link("bin/rm", "/usr/bin/rm"),
                    Env("PATH", "<root>/bin"),
                    Env("MIOS_DRIFT_REQUIRE_TOOLS", "1"),
                ],
                &["check_resolver_twin_parity: python3 is required under MIOS_DRIFT_REQUIRE_TOOLS=1 and is not installed"],
            ),
            ("no resolver where one is configured", &[NO_RESOLVER], &[RESOLVER_MISSING]),
            (
                "another endpoint from userenv.sh",
                &[Append(USERENV, "export MIOS_AI_ENDPOINT=\"corrupted-drift-endpoint\"\n")],
                &[
                    "MIOS_AI_ENDPOINT=corrupted-drift-endpoint",
                    "userenv.sh and mios_toml.py disagree on the layered MIOS_AI_* set",
                ],
            ),
        ],
    },
    Fault {
        check: "check_value_aliases",
        base: Files(&[SNAPSHOT, SSOT]),
        setup: &[Write(ALIASES, "MIOS_PGVECTOR_USER\tMIOS_PG_USER\tderive\n")],
        rows: &[
            (
                "a derived pair with two values",
                &[Append(ALIASES, "MIOS_A2A_COUNCIL\tMIOS_A2A_DISCOVER_PORT\tderive\n")],
                &["MIOS_A2A_COUNCIL='false' != MIOS_A2A_DISCOVER_PORT="],
            ),
            (
                "an alias called a coincidence",
                &[Append(ALIASES, "MIOS_PORTS_RADOSGW\tMIOS_RADOSGW_PORT\tkeep-distinct\t# one port, mislabelled a coincidence\n")],
                &["MIOS_PORTS_RADOSGW and MIOS_RADOSGW_PORT both carry ports.radosgw"],
            ),
            (
                "a coincidence without a reason",
                &[Append(ALIASES, "MIOS_SCHED_URGENCY_HIGH\tMIOS_SSOT_TABLES_MAX_UNCONSUMED\tkeep-distinct\n")],
                &["MIOS_SCHED_URGENCY_HIGH / MIOS_SSOT_TABLES_MAX_UNCONSUMED is keep-distinct without a reason"],
            ),
            (
                "a coincidence with its reason",
                &[Append(ALIASES, "MIOS_SCHED_URGENCY_HIGH\tMIOS_SSOT_TABLES_MAX_UNCONSUMED\tkeep-distinct\t# a priority level and a ceiling, set for different causes\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_var_closure",
        base: Files(&[USERENV]),
        setup: &[
            Write(SSOT, "[a]\nv = 1\n"),
            Write("tools/known.sh", "echo \"${MIOS_LISTED_PROBE}\"\n"),
            Write(CLOSURE, "# name\twhere\n#!ceiling 1\nMIOS_LISTED_PROBE\ttools/known.sh:1\n"),
        ],
        rows: &[
            ("an unset variable read in automation", &[Write("automation/probe.sh", READS_PROBE)], &[NOT_EMITTED]),
            ("one read in tools", &[Write("tools/probe.sh", READS_PROBE)], &[NOT_EMITTED]),
            ("one read in usr/libexec/mios", &[Write("usr/libexec/mios/probe.sh", READS_PROBE)], &[NOT_EMITTED]),
            (
                "one only a Rust test hands over",
                &[
                    Write("automation/probe.sh", READS_PROBE),
                    Write("src/mios-rs/a/src/a.rs", "fn b() {}\n#[cfg(test)]\nfn a() {\n    c.env(\"MIOS_NEVER_EMITTED_PROBE\", \"1\");\n}\n"),
                ],
                &[NOT_EMITTED],
            ),
            (
                "a name taken off the ledger",
                &[Swap(CLOSURE, "MIOS_LISTED_PROBE\ttools/known.sh:1\n", "")],
                &["tools/known.sh:1: MIOS_LISTED_PROBE referenced but not emitted or on closure ledger"],
            ),
            (
                "a listed name nothing reads",
                &[Append(CLOSURE, "MIOS_GHOST_NAME\tnowhere\n")],
                &["MIOS_GHOST_NAME is no longer found"],
            ),
            (
                "a ledger without a ceiling",
                &[Swap(CLOSURE, "#!ceiling 1\n", "")],
                &["var-closure-baseline.tsv: carries no #!ceiling"],
            ),
            ("no ledger", &[Gone(CLOSURE)], &["var-closure-baseline.tsv: No such file"]),
        ],
    },
    Fault {
        check: "check_root_toml_subset",
        base: Files(&[SSOT]),
        setup: &[Write("mios.toml", "[meta]\nmios_version = \"1\"\n")],
        rows: &[(
            "a key the shipped mios.toml lacks",
            &[Append("mios.toml", "[meta.nonexistent_drift_test_section]\nfake_key_drift_assertion = \"drift\"\n")],
            &["meta.nonexistent_drift_test_section.fake_key_drift_assertion"],
        )],
    },
    Fault {
        check: "check_toml_projection",
        base: Files(&["usr/libexec/mios/mios-sync-toml", "tools/lib/miosd.sh"]),
        setup: &[
            Write(SSOT, "[colors]\naccent = \"#1A407F\"\n"),
            Write("mios.toml", "[colors]\naccent = \"#1A407F\"\n"),
            Write("bootstrap/mios.toml", "[colors]\naccent = \"#1A407F\"\n"),
            Env("MIOS_BOOTSTRAP_ROOT", "<root>/bootstrap"),
        ],
        rows: &[
            (
                "another colour in the root copy",
                &[Swap("mios.toml", "#1A407F", "#DEAD00")],
                &["DRIFT: <root>/mios.toml", "a mios.toml derived copy drifted from the canonical"],
            ),
            (
                "another colour in the installer's copy",
                &[Swap("bootstrap/mios.toml", "#1A407F", "#DEAD00")],
                &["DRIFT: <root>/bootstrap/mios.toml", "a mios.toml derived copy drifted from the canonical"],
            ),
        ],
    },
    Fault {
        check: "check_globals_image_parity",
        base: Files(&[SSOT, GLOBALS_SH, GLOBALS_PS1]),
        setup: &[],
        rows: &[
            (
                "another image in globals.sh",
                &[Swap(GLOBALS_SH, "{MIOS_IMAGE_NAME:=", "{MIOS_IMAGE_NAME:=localhost/")],
                &["globals.sh default MIOS_IMAGE_NAME=localhost/", " != mios.toml [image].name="],
            ),
            (
                "another image in globals.ps1",
                &[Swap(GLOBALS_PS1, "\n$defaultImageName = '", "\n$defaultImageName = 'localhost/")],
                &["globals.ps1 defaultImageName=localhost/", " != mios.toml [image].name="],
            ),
        ],
    },
    Fault {
        check: "check_userenv_parity",
        base: Files(&["tools/lib/userenv.sh", USERENV]),
        setup: &[],
        rows: &[
            (
                "a hand edit of the shipped copy",
                &[Append(USERENV, "# hand-edit\n")],
                &["usr/lib/mios/userenv.sh drifted from the authoritative tools/lib/userenv.sh"],
            ),
            (
                "no shipped copy",
                &[Gone(USERENV)],
                &["userenv.sh twin missing, so parity is unverifiable: usr/lib/mios/userenv.sh"],
            ),
        ],
    },
    Fault {
        check: "check_raw_toml_readers",
        base: Files(&[]),
        setup: &[Write(AGENT_PIPE, "import mios_toml\n")],
        rows: &[
            (
                "a lookup of MIOS_TOML",
                &[Write(PIPE_PROBE, "import os\np = os.environ.get(\"MIOS_TOML\")\n")],
                &["mios_probe.py (reads MIOS_TOML env var directly)"],
            ),
            (
                "mios.toml opened by its path",
                &[Write(PIPE_PROBE, RAW_OPEN)],
                &["mios_probe.py (hardcoded open of mios.toml)"],
            ),
            ("the same in a test", &[Write("usr/lib/mios/agent-pipe/test_mios_probe.py", RAW_OPEN)], &[]),
        ],
    },
    Fault {
        check: "check_adhoc_toml_parsers",
        base: Files(&["installation/mios-common.ps1"]),
        setup: &[],
        rows: &[(
            "a hand-rolled TOML reader",
            &[Write("tests/probe.ps1", "$raw = Get-Content -Raw 'mios.toml'\nif ($raw -match '(?s)\\[ports\\](.*)') { $ports = $Matches[1] }\n")],
            &["tests/probe.ps1 regex-parses mios.toml itself"],
        )],
    },
    Fault {
        check: "check_ps_port_fallback_ssot",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "another port to fall back on",
            &[Write("tests/probe.ps1", "$p = Get-PortFromSsot 'ports' 'cockpit' 9090\n")],
            &["tests/probe.ps1 fallback cockpit=9090 drifted from mios.toml [ports].cockpit=8110"],
        )],
    },
];

pub const CASES: &[Case] = &[
    (
        "check_no_generated_prose_in_resolvers: a header line in a rendered resolver",
        || {
            broken(
                &rendered_globals()?,
                "check_no_generated_prose_in_resolvers",
                &[(
                    GLOBALS_SH,
                    |text| text + "# AI-hint: test prose line\n",
                    &[
                        "automation/lib/globals.sh:",
                        " contains prose header 'AI-hint:'",
                    ],
                )],
            )
        },
    ),
    ("check_globals_generated: a constant added by hand", || {
        broken(
            &rendered_globals()?,
            "check_globals_generated",
            &[(
                GLOBALS_SH,
                |text| text + "\n[ -n \"${MIOS_INJECTED_DRIFT+x}\" ] || MIOS_INJECTED_DRIFT=1\n",
                &["    automation/lib/globals.sh\n", STALE],
            )],
        )
    }),
    ("check_globals_ports: a port edited by hand", || {
        broken(
            &rendered_globals()?,
            "check_globals_ports",
            &[
                (
                    GLOBALS_SH,
                    |text| {
                        let port =
                            regex::Regex::new(r#"(?m)^: "\$\{MIOS_PORTS_[A-Z0-9_]+:=\d+\}""#);
                        let planted = ": \"$${MIOS_PORTS_PROBE:=1}\"";
                        port.unwrap().replace(&text, planted).into_owned()
                    },
                    &["    automation/lib/globals.sh\n", STALE],
                ),
                (
                    GLOBALS_PS1,
                    |text| text + "# hand-edit\n",
                    &["    automation/lib/globals.ps1\n", STALE],
                ),
            ],
        )
    }),
    (
        "check_resolved_env_lossless: a name the resolver no longer emits, and a changed value",
        || {
            const MORE: &str = "usr/lib/mios/mios.d/99-probe.toml";
            let files = || Tree::new(&Files(&[SNAPSHOT, SSOT]), &[&[Write(MORE, "[finetune]\n")]]);
            // The baseline comes from another folder: no path of the checkout may be in it.
            let (tree, other) = (files()?, files()?);
            let snapshot = run("bash").args([other.root().join(SNAPSHOT)]);
            let env = snapshot.env("MIOS_NATIVE_BIN_DIR", programs()).ok()?;
            let baseline = "usr/share/mios/reference/env-baseline.txt";
            tree.put(baseline, &env)?;
            broken(
                &tree,
                "check_resolved_env_lossless",
                &[
                    (
                        baseline,
                        |text| text + "MIOS_INJECTED_DUMMY_KEY=injected_val\n",
                        &[
                            "\n-MIOS_INJECTED_DUMMY_KEY=injected_val\n",
                            "resolved environment drifted from",
                        ],
                    ),
                    (
                        MORE,
                        |text| text + "output_tag = \"probe-drift\"\n",
                        &[
                            "[lossless-env-drift]",
                            "\n+MIOS_FINETUNE_OUTPUT_TAG=probe-drift\n",
                        ],
                    ),
                ],
            )
        },
    ),
    (
        "check_no_duplicate_value_key: two keys with one new value",
        || duplicates("true"),
    ),
    (
        "check_no_duplicate_value_key: the same, judged by mios-gate",
        || duplicates("false"),
    ),
];

const STALE: &str = "are stale -- they are GENERATED IN FULL from mios.toml";

/// A file, its broken text, and what the check must say of it.
type Break<'a> = (&'static str, fn(String) -> String, &'a [&'a str]);

/// The check passes on the tree, and names each file that was broken.
fn broken(tree: &Tree, check: &str, breaks: &[Break]) -> Check {
    accepted(tree, check)?;
    for (path, change, says) in breaks {
        let good = tree.text(path);
        let bad = change(good.clone());
        assert_ne!(good, bad, "nothing to change in {path}");
        tree.put(path, &bad)?;
        refused(tree, check, says)?;
        tree.put(path, &good)?;
    }
    Ok(())
}

fn accepted(tree: &Tree, check: &str) -> Check {
    let done = tree.gate(check)?;
    match done.code {
        0 => Ok(()),
        _ => Err(format!("was refused:\n{}", done.out).into()),
    }
}

fn refused(tree: &Tree, check: &str, says: &[&str]) -> Check {
    let done = tree.gate(check)?;
    if done.code == 0 {
        return Err(format!("was accepted, expected: {says:?}\n{}", done.out).into());
    }
    has(&done.out, says).map_err(|e| format!("{e}\n{}", done.out).into())
}

/// The shipped mios.toml and the resolvers mios-gen writes from it.
fn rendered_globals() -> Result<Tree, Box<dyn Error>> {
    let tree = Tree::new(&Files(&[SSOT]), &[])?;
    let render = run(programs().join("mios-gen")).args(["render-globals", "--root"]);
    render.args([tree.root()]).ok()?;
    Ok(tree)
}

/// The shipped settings with a ledger that is up to date, then with new duplicates.
/// `compiled` is [migration].use_rust_value_dup, which picks the program that judges.
fn duplicates(compiled: &str) -> Check {
    const CHECK: &str = "check_no_duplicate_value_key";
    let tree = Tree::new(&Files(&[SNAPSHOT, SSOT, ALIASES, DUPLICATES]), &[])?;
    let flag = regex::Regex::new("(?m)^use_rust_value_dup = [a-z]+")?;
    let settings = tree.text(SSOT);
    let settings = flag.replace(&settings, format!("use_rust_value_dup = {compiled}"));
    tree.put(SSOT, &settings)?;
    let renew = run(programs().join("mios-gate")).args(["no-duplicate-value-key", "--root"]);
    let renew = renew
        .args([tree.root()])
        .env("MIOS_VALUE_DUP_BASELINE_BUMP", "1");
    renew.env("MIOS_NATIVE_BIN_DIR", programs()).ok()?;
    accepted(&tree, CHECK)?;
    let judged = tree.gate(CHECK)?.out.contains("ceiling (compiled)");
    assert_eq!(judged.to_string(), compiled, "judged by the other program");

    let aliases = tree.text(ALIASES);
    let two = "\n[probe_dup]\nalpha = \"ZZPROBEVALUE4271\"\nbeta = \"ZZPROBEVALUE4271\"\n";
    tree.put(SSOT, &format!("{settings}{two}"))?;
    let new = "'ZZPROBEVALUE4271' is declared by MIOS_PROBE_DUP_ALPHA, MIOS_PROBE_DUP_BETA";
    refused(&tree, CHECK, &["NEW duplicate-value group", new])?;

    let reason = "# two planted settings that agree by accident";
    let row = format!("MIOS_PROBE_DUP_ALPHA\tMIOS_PROBE_DUP_BETA\tkeep-distinct\t{reason}\n");
    tree.put(ALIASES, &(aliases + &row))?;
    accepted(&tree, CHECK)?;

    // One more key in a group the ledger tolerates leaves the number of groups as it was.
    let ledger = tree.text(DUPLICATES);
    let groups = ledger.lines().filter(|line| !line.starts_with('#'));
    let mut values = groups.filter_map(|line| line.split('\t').next());
    let plain = |v: &&str| {
        v.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    let value = values
        .find(plain)
        .ok_or("the ledger holds no plain value")?;
    let joiner = format!("\n[probe_grow]\njoiner = \"{value}\"\n");
    tree.put(SSOT, &format!("{settings}{joiner}"))?;
    let grew = format!("group '{value}' GREW: MIOS_PROBE_GROW_JOINER now also declare it");
    refused(&tree, CHECK, &[&grew])
}
