// AI-hint: Planted faults for the checks of the drift gate on agent plane.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const HOST_CONFIG: &str = "etc/mios/ai/config.json";
const VENDOR_CONFIG: &str = "usr/share/mios/ai/v1/config.json";
const LOCAL: &str = r#""base_url":"http://localhost:"#;
const CATALOG: &str = "usr/share/mios/ai/v1/tools.generated.json";
const SURFACE: &str = "usr/share/mios/ai/v1/surface.generated.json";
const SERVER: &str = "src/mios-rs/mios-agent-pipe/src/server/run.rs";
const ROUTER: &str = "src/mios-rs/mios-agent-pipe/src/routing/router.rs";
const CORPUS: &str = "usr/lib/mios/agent-pipe/tests/router_corpus.json";
const BOUNDARIES: &str = "usr/share/mios/pipe-boundaries.manifest.json";
const UNTESTED: &str = "usr/lib/mios/agent-pipe/mios_pipe/identity/untested.py";
const UNNAMED: &str = "mios_pipe/identity/untested.py is named by no unit test";
const CALLER: &str = "usr/lib/mios/agent-pipe/mios_caller.py";
const PROBE: &str = "tools/probe.py";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_ai_config_projection",
        base: Files(&[SSOT, HOST_CONFIG, VENDOR_CONFIG]),
        setup: &[],
        rows: &[
            (
                "the host copy's port edited by hand",
                &[Swap(
                    HOST_CONFIG,
                    LOCAL,
                    r#""base_url":"http://localhost:1"#,
                )],
                &["etc/mios/ai/config.json differs from its projection"],
            ),
            (
                "the vendor copy's port edited by hand",
                &[Swap(
                    VENDOR_CONFIG,
                    LOCAL,
                    r#""base_url":"http://localhost:1"#,
                )],
                &["usr/share/mios/ai/v1/config.json differs from its projection"],
            ),
            (
                "a port moved in mios.toml only",
                &[Swap(
                    SSOT,
                    "agent_pipe         = 8",
                    "agent_pipe         = 1",
                )],
                &[
                    "etc/mios/ai/config.json differs from its projection",
                    "usr/share/mios/ai/v1/config.json differs from its projection",
                ],
            ),
            (
                "no host copy",
                &[Gone(HOST_CONFIG)],
                &["etc/mios/ai/config.json is missing or unreadable"],
            ),
            (
                "no vendor copy",
                &[Gone(VENDOR_CONFIG)],
                &["usr/share/mios/ai/v1/config.json is missing or unreadable"],
            ),
        ],
    },
    Fault {
        check: "check_artifact_prompt",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a line added by hand",
                &[Append("ARTIFACT-PROMPT.md", "\nhand edit\n")],
                &["ARTIFACT-PROMPT.md differs from its projection -- it was hand-edited"],
            ),
            (
                "no prompt",
                &[Gone("ARTIFACT-PROMPT.md")],
                &["ARTIFACT-PROMPT.md is missing or unreadable"],
            ),
        ],
    },
    Fault {
        check: "check_ai_manifests_fresh",
        base: Rendered,
        setup: &[],
        rows: &[(
            "a manifest replaced by hand",
            &[Write("tools/manifest.json", "{\"drift\":\"injected\"}\n")],
            &["Manifest drift detected: tools/manifest.json"],
        )],
    },
    Fault {
        check: "check_ai_manifest",
        base: Files(&[SSOT, CATALOG]),
        setup: &[
            Write("usr/lib/mios/agent-pipe/mios_manifest.py", ""),
            Write(
                "usr/lib/mios/agent-pipe/mios_pipe/lifecycle/manifest.py",
                "",
            ),
        ],
        rows: &[
            (
                "a declared verb missing, and one that nothing declares",
                &[Swap(
                    CATALOG,
                    r#""name": "a2a_delegate""#,
                    r#""name": "ghost""#,
                )],
                &[
                    "+ verb 'a2a_delegate' in SSOT but not in committed manifest",
                    "- verb 'ghost' in committed manifest but not in SSOT",
                ],
            ),
            (
                "an entry edited by hand",
                &[Swap(
                    CATALOG,
                    r#""model_name": "delegate_subtask_to_peer_agent""#,
                    r#""model_name": "edited""#,
                )],
                &["~ verb 'a2a_delegate' changed (regenerate the manifest)"],
            ),
        ],
    },
    Fault {
        check: "check_ai_metadata_fresh",
        base: Rendered,
        setup: &[],
        rows: &[(
            "a hint edited by hand",
            &[Swap(
                "usr/share/mios/ai/v1/metadata.json",
                "\"hint\": \"Native AI header metadata catalog",
                "\"hint\": \"Planted catalog",
            )],
            &["entry tools/native/mios-gen/src/ai_metadata.rs: differs in hint"],
        )],
    },
    Fault {
        check: "check_agent_schema",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "a local agent without health_gate",
            &[Swap(
                SSOT,
                "role     = \"general\"\nhealth_gate = true\n",
                "role     = \"general\"\n",
            )],
            &["[agents.hermes] missing required field 'health_gate' in block"],
        )],
    },
    Fault {
        check: "check_agent_pipe_budgets",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a required width removed",
                &[Swap(SSOT, "\nswarm_max_width ", "\n# swarm_max_width ")],
                &["required budget key(s) missing", "swarm_max_width"],
            ),
            (
                "a key that nothing reads",
                &[Swap(
                    SSOT,
                    "\n[agent_pipe]\n",
                    concat!("\n[agent_pipe]\nbudget_nobody_", "reads = 1\n"),
                )],
                &[
                    "no consumer and are not registered",
                    concat!("budget_nobody_", "reads"),
                ],
            ),
            (
                "the program not built",
                &[Env("MIOS_NATIVE_BIN_DIR", "<root>/empty")],
                &["mios-aiplane-lint is required"],
            ),
        ],
    },
    Fault {
        check: "check_council_gate_ssot",
        base: Files(&[SSOT]),
        setup: &[Write(
            CALLER,
            "KEYS = 'diversity_gate diversity_threshold \
             aggregator_bypass aggregator_bypass_threshold'\n",
        )],
        rows: &[(
            "a key missing from the settings",
            &[Swap(
                SSOT,
                "\ndiversity_threshold         =",
                "\n# diversity_threshold =",
            )],
            &["agent_pipe.council.diversity_threshold: missing policy or source consumer"],
        )],
    },
    Fault {
        check: "check_router_parity",
        base: Files(&[
            CORPUS,
            ROUTER,
            "src/mios-rs/mios-agent-pipe/src/routing/reflect.rs",
        ]),
        setup: &[],
        rows: &[
            (
                "a row that the router contradicts",
                &[Swap(
                    CORPUS,
                    "\"intent\":\"dag\",\"nodes\":[]},\"expected_mode\":\"dag\"",
                    "\"intent\":\"dag\",\"nodes\":[]},\"expected_mode\":\"chat\"",
                )],
                &["expects chat, and the router says dag"],
            ),
            (
                "an intent of the router that the corpus lacks",
                &[Swap(ROUTER, "\"dag\" =>", "\"swarm\" | \"dag\" =>")],
                &["unmapped intent: swarm in src/mios-rs/mios-agent-pipe/src/routing/router.rs"],
            ),
            (
                "a branch on an intent the corpus lacks",
                &[Write(
                    "src/mios-rs/mios-agent-pipe/src/routing/branch.rs",
                    "fn f() -> bool {\n    plan[\"intent\"] == \"unmapped\"\n}\n",
                )],
                &["unmapped intent: unmapped in src/mios-rs/mios-agent-pipe/src/routing/branch.rs"],
            ),
            (
                "no corpus",
                &[Gone(CORPUS)],
                &["router_corpus.json is missing, so no row says where a plan goes"],
            ),
            ("no router", &[Gone(ROUTER)], &["no router under src/mios-rs/mios-agent-pipe/src"]),
        ],
    },
    Fault {
        check: "check_module_test_coverage",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[refactor]\nsubmodule_roots = [\"mios_pipe/\"]\n"),
            Write("usr/share/mios/reference/python-untested-baseline.txt", ""),
            Write("usr/lib/mios/agent-pipe/mios_pipe/tested.py", ""),
            Write("tests/test-tested.py", "import mios_pipe.tested\n"),
            Write("tools/tested.py", ""),
            Write("tools/test_tested.py", "import tested\n"),
            Write("usr/libexec/mios/README", ""),
        ],
        rows: &[
            ("a module no test names", &[Write(UNTESTED, "")], &[UNNAMED]),
            (
                "an empty test file that has the module's name",
                &[
                    Write(UNTESTED, ""),
                    Write("usr/lib/mios/agent-pipe/test_mios_untested.py", ""),
                ],
                &[UNNAMED],
            ),
            (
                "a tool without a test of its own",
                &[Write("tools/untested.py", "")],
                &["untested python module not in baseline: tools/untested.py"],
            ),
        ],
    },
    Fault {
        check: "check_pipe_boundaries",
        base: Rendered,
        setup: &[],
        rows: &[
            (
                "no manifest",
                &[Gone(BOUNDARIES)],
                &["pipe-boundaries.manifest.json is missing"],
            ),
            ("a stale manifest", &[Append(BOUNDARIES, "\n")], &["STALE:"]),
        ],
    },
    Fault {
        check: "check_pipe_extraction_parity",
        base: Files(&[
            "tools/drift-checks.py",
            "tools/mios_tracked.py",
            "usr/lib/mios/agent-pipe/mios_pipe/observability/session_events.py",
        ]),
        setup: &[],
        rows: &[(
            "a module that imports the server",
            &[Append(
                "usr/lib/mios/agent-pipe/mios_pipe/observability/session_events.py",
                "\nimport server\n",
            )],
            &[
                "mios_pipe/observability/session_events.py:",
                ": import server",
            ],
        )],
    },
    Fault {
        check: "check_surface_parity",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a route the record lacks",
                &[Swap(
                    "src/mios-rs/mios-agent-pipe/src/routing/audio.rs",
                    "        .route(\"/v1/audio/speech\", post(speech))\n",
                    "        .route(\"/v1/audio/speech\", post(speech).get(speech))\n",
                )],
                &["routes: ADDED 'GET /v1/audio/speech -> routing::audio'"],
            ),
            (
                "a recorded route the server lost",
                &[Swap(
                    SURFACE,
                    "\"routes\": [\n",
                    "\"routes\": [\n    \"GET /gone -> gone\",\n",
                )],
                &["routes: REMOVED 'GET /gone -> gone' (in the record, gone from the Rust server)"],
            ),
            (
                "a router the server no longer mounts",
                &[Swap(SERVER, "    (\"audio\", audio::router),\n", "")],
                &["routes: REMOVED 'POST /v1/audio/speech -> routing::audio'"],
            ),
            (
                "a route whose method cannot be read",
                &[Swap(
                    "src/mios-rs/mios-agent-pipe/src/routing/audio.rs",
                    "post(speech)",
                    "SPEECH",
                )],
                &["the served routes are unknown: routing::audio: no method in \"SPEECH\""],
            ),
            (
                "no Rust server",
                &[Gone(SERVER)],
                &["the served routes are unknown: src/mios-rs/mios-agent-pipe/src/server/run.rs is missing"],
            ),
        ],
    },
    Fault {
        check: "check_unwired_modules",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[drift]\ndenylist = []\n[drift.lint]\npython = \"python3\"\n\
                 [drift.modules]\nimport_roots = [\"usr/lib/mios/agent-pipe\", \"tools\"]\n",
            ),
            Write(
                "usr/lib/mios/agent-pipe/mios_probe.py",
                "def probe():\n    return 1\n",
            ),
            Write(CALLER, "import mios_probe\nVALUE = mios_probe.probe()\n"),
            Link("tools/installed.py", "../usr/bin/mios-install"),
        ],
        rows: &[
            (
                "a module imported but never called",
                &[Write(CALLER, "import mios_probe  # noqa: F401\n")],
                &["mios_probe: imported by agent-pipe but no real (non-test) call site"],
            ),
            (
                "a stale entry on the list of exceptions",
                &[Swap(SSOT, "denylist = []", "denylist = [\"mios_stale\"]")],
                &["mios_stale: listed in _UNWIRED_ALLOW but now WIRED or removed"],
            ),
        ],
    },
    Fault {
        check: "check_python_lint",
        base: Files(&["automation/lint-python.sh"]),
        setup: &[Write("tools/clean.py", "y = 1\n")],
        rows: &[
            (
                "a file that does not parse",
                &[Write(PROBE, "def broken(:\n    pass\n")],
                &[
                    "Python compilation failed for <root>/tools/probe.py",
                    "python linting reported compilation/syntax error(s)",
                ],
            ),
            (
                "a file in an encoding that does not exist",
                &[Write(PROBE, "# -*- coding: no-such-codec -*-\nx = 1\n")],
                &[
                    "Python compilation failed for <root>/tools/probe.py",
                    "python linting reported compilation/syntax error(s)",
                ],
            ),
            ("a second good file", &[Write(PROBE, "x = 1\n")], &[]),
        ],
    },
    Fault {
        check: "check_agentpipe_mypy",
        base: Whole,
        setup: &[],
        rows: &[(
            "a value of the wrong type",
            &[Append(
                "usr/lib/mios/agent-pipe/mios_pipe/context/kvgc.py",
                "\n_bad_type_probe: int = \"text\"\n",
            )],
            &[
                "mios_pipe/context/kvgc.py:",
                "Incompatible types in assignment",
            ],
        )],
    },
    Fault {
        check: "check_llms_txt",
        base: Files(&[]),
        setup: &[
            Write("a.sh", ""),
            Write(
                "llms.txt",
                "# mios\n\n> An index.\n\n## Files\n\n- [a](a.sh): a script\n",
            ),
        ],
        rows: &[
            (
                "a header tag that reads as a title",
                &[Swap(
                    "llms.txt",
                    "# mios\n",
                    concat!("# AI-", "hint: planted\n# mios\n"),
                )],
                &["line 1: `# AI-hint:` is a source-header tag, not a heading"],
            ),
            (
                "prose under the last heading",
                &[Append("llms.txt", "\nA prose paragraph.\n")],
                &["line 9: not a"],
            ),
        ],
    },
    Fault {
        check: "check_gate_index",
        base: Rendered,
        setup: &[],
        rows: &[(
            "a row added by hand",
            &[Append(
                "usr/share/mios/reference/drift-gate-index.tsv",
                concat!("check_pl", "anted\tplanted\tplanted\n"),
            )],
            &["drift-gate-index.tsv is out of sync with 98-drift-checks.sh"],
        )],
    },
];
pub const CASES: &[Case] = &[];
