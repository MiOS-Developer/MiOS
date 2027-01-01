// AI-hint: Planted faults for the checks of the drift gate on code quality, language ratchets and shims.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const RUNNER: &str = "usr/lib/mios/agent-pipe/run_tests.py";
const CODEMODE: &str = "usr/lib/mios/agent-pipe/mios_pipe/routing/codemode.py";
const SERVER: &str = "usr/lib/mios/agent-pipe/server.py";
const PROBE: &str = "usr/lib/mios/agent-pipe/probe.py";
const TOOL: &str = "usr/libexec/mios/mios-probe";
const PHASE: &str = "automation/10-probe.sh";
/// The programs of the tree's own bin before the system's.
const STAND_INS: Do = Env("PATH", "<root>/bin:/usr/local/bin:/usr/bin:/bin");
const LONG: &str = "#!/bin/bash\necho 1\necho 2\necho 3\necho 4\n";

pub const FAULTS: &[Fault] = &[
    // A stand-in for the suite and its plug-ins: the gate has to hand over the floor and the verdict.
    Fault {
        check: "check_agentpipe_coverage",
        base: Files(&[]),
        setup: &[
            Env("PYTHONPATH", "<root>/plugins"),
            Write("plugins/pytest.py", ""),
            Write("plugins/pytest_cov.py", ""),
            Write(
                RUNNER,
                "import sys\nfloor = float(sys.argv[sys.argv.index('--cov-fail-under') + 1])\nif floor > 50:\n    sys.exit(f'coverage 50% is under {floor}%')\n",
            ),
        ],
        rows: &[
            (
                "a suite under the floor",
                &[Env("MIOS_AGENTPIPE_COVERAGE_FLOOR", "60")],
                &["VIOLATION: check_agentpipe_coverage: coverage 50% is under 60.0%"],
            ),
            (
                "no suite",
                &[Gone(RUNNER)],
                &["check_agentpipe_coverage: agent-pipe run_tests.py missing"],
            ),
        ],
    },
    Fault {
        check: "check_codemode_no_dynamic_exec",
        base: Files(&[
            CODEMODE,
            "usr/lib/mios/agent-pipe/mios_pipe/__init__.py",
            "usr/lib/mios/agent-pipe/mios_pipe/routing/__init__.py",
            "usr/lib/mios/agent-pipe/mios_pipe/routing/jsonsalvage.py",
        ]),
        setup: &[],
        rows: &[(
            "an eval in code mode",
            &[Append(CODEMODE, "\n\ndef planted(x):\n    return eval(x)\n")],
            &["mios_pipe/routing/codemode.py:", " eval()"],
        )],
    },
    Fault {
        check: "check_no_adhoc_httpx_client",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[drift.adhoc_httpx_clients]\nfactories = []\n[drift.adhoc_httpx_clients.ceilings]\n\"usr/lib/mios/agent-pipe/probe.py\" = 1\n"),
            Write(PROBE, "client = httpx.AsyncClient()\n"),
        ],
        rows: &[(
            "a second client of its own",
            &[Append(PROBE, "other = httpx.AsyncClient()\n")],
            &["usr/lib/mios/agent-pipe/probe.py opens 2 ad-hoc httpx.AsyncClient( (ceiling 1)"],
        )],
    },
    Fault {
        check: "check_no_blocking_in_async",
        base: Files(&["tools/drift-checks.py", "tools/mios_tracked.py"]),
        setup: &[Write(SERVER, "import time\ndef plain():\n    time.sleep(1)\n")],
        rows: &[(
            "a sleep that stops the event loop",
            &[Append(SERVER, "async def waits():\n    time.sleep(1)\n")],
            &["usr/lib/mios/agent-pipe/server.py:5: blocking time.sleep inside async def"],
        )],
    },
    // A stand-in for cargo, which finds what the variable names.
    Fault {
        check: "check_rust_quality",
        base: Files(&[]),
        setup: &[
            STAND_INS,
            Program(
                "bin/cargo",
                "#!/bin/sh\n[ \"$1\" != \"$BROKEN\" ] || { echo 'error: planted'; exit 1; }\n",
            ),
            Write(SSOT, "[drift.rust_quality]\nworkspaces = [\"ws\"]\nexclude_crates = []\ndeny_lints = []\ndeny_lint_workspaces = []\n"),
            Write("ws/Cargo.toml", "[workspace]\n"),
        ],
        rows: &[
            (
                "another format",
                &[Env("BROKEN", "fmt")],
                &["check_rust_quality: ws is not rustfmt-clean", "error: planted"],
            ),
            (
                "a clippy finding",
                &[Env("BROKEN", "clippy")],
                &["check_rust_quality: ws clippy -D warnings failed"],
            ),
            (
                "a failing test",
                &[Env("BROKEN", "test")],
                &["check_rust_quality: ws cargo test failed"],
            ),
            (
                "a workspace that is gone",
                &[Gone("ws")],
                &["check_rust_quality: ws/Cargo.toml is missing"],
            ),
        ],
    },
    Fault {
        check: "check_native_workspace_gated",
        base: Files(&[]),
        setup: &[
            Program(
                "bin/cargo",
                "#!/bin/sh\nfor last; do :; done\necho \"{\\\"packages\\\": [{\\\"manifest_path\\\": \\\"$(dirname \"$last\")/member/Cargo.toml\\\"}]}\"\n",
            ),
            Env("MIOS_CARGO_BIN", "<root>/bin/cargo"),
            Write("tools/native/Cargo.toml", ""),
            Write("tools/native/member/Cargo.toml", ""),
            Write(".github/workflows/ci.yml", "      cargo test --workspace\n"),
        ],
        rows: &[
            (
                "a crate outside the workspace",
                &[Write("tools/native/stray/Cargo.toml", "")],
                &["tools/native/stray has a Cargo.toml but is not a workspace member"],
            ),
            (
                "no test step in CI",
                &[Write(".github/workflows/ci.yml", "      # cargo test --workspace\n")],
                &["CI workflows run cargo test --workspace 0 time(s) for 1 workspaces"],
            ),
        ],
    },
    Fault {
        check: "check_ratchet_ceilings_present",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "a ceiling without its key",
            &[Swap(SSOT, "\nmax_tree_depth ", "\nmax_planted_depth ")],
            &["[legibility].max_tree_depth is absent"],
        )],
    },
    Fault {
        check: "check_shim_delegates",
        base: Files(&[]),
        setup: &[
            STAND_INS,
            Program(
                "bin/cargo",
                "#!/bin/sh\necho \"{\\\"packages\\\": [{\\\"name\\\": \\\"mios-foo\\\", \\\"targets\\\": [{\\\"name\\\": \\\"mios-foo\\\", \\\"kind\\\": [\\\"bin\\\"], \\\"src_path\\\": \\\"$PWD/main.rs\\\"}]}]}\"\n",
            ),
            Write("tools/native/Cargo.toml", ""),
            Write("tools/native/main.rs", ""),
            Write(SSOT, "[langx.ported.foo]\nbash = \"usr/libexec/mios/foo\"\ncrate = \"mios-foo\"\n"),
            Write("usr/libexec/mios/foo", "#!/usr/bin/env bash\nexec mios-foo \"$@\"\n"),
        ],
        rows: &[(
            "a shim that runs another program",
            &[Write("usr/libexec/mios/foo", "#!/usr/bin/env bash\n# exec mios-foo\nexec /usr/bin/true\n")],
            &["foo: usr/libexec/mios/foo has no `exec` line dispatching to mios-foo"],
        )],
    },
    Fault {
        check: "check_bash_thin_glue_budget",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[laws.thin_glue]\nmax_lines = 4\nmax_functions = 1\nroots = [\"automation\"]\ngrandfathered = [\n  \"automation/old.sh\",\n]\n"),
            Write("automation/old.sh", LONG),
        ],
        rows: &[
            (
                "a new long script",
                &[Write(PHASE, LONG)],
                &["automation/10-probe.sh (5 lines, 0 functions)", "bash over 4 lines or 1 functions"],
            ),
            (
                "an old one that is short now",
                &[Write("automation/old.sh", "#!/bin/bash\n")],
                &["[laws.thin_glue].grandfathered lists files that are gone or now within budget"],
            ),
        ],
    },
    Fault {
        check: "check_libexec_bash_ratchet",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[langx]\nlibexec_bash_ceiling = 1\n"),
            Program(TOOL, "#!/bin/bash\n"),
        ],
        rows: &[
            (
                "one bash tool more",
                &[Program("usr/libexec/mios/sub/mios-other", "#!/usr/bin/env bash\n")],
                &["usr/libexec/mios holds 2 bash/sh tools against [langx].libexec_bash_ceiling=1"],
            ),
            (
                "no ceiling",
                &[Write(SSOT, "[langx]\n")],
                &["[langx].libexec_bash_ceiling is absent"],
            ),
            (
                "one Python tool more",
                &[Program("usr/libexec/mios/mios-other", "#!/usr/bin/env python3\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_libexec_build_cruft",
        base: Files(&[]),
        setup: &[Write(TOOL, "")],
        rows: &[
            (
                "a tracked backup and a compiled module",
                &[Write("usr/libexec/mios/gen.bak", ""), Write("usr/libexec/mios/__pycache__/a.pyc", "")],
                &["tracked build cruft under usr/libexec/mios", "usr/libexec/mios/__pycache__/a.pyc usr/libexec/mios/gen.bak"],
            ),
            (
                "a backup that git does not track",
                &[Loose("usr/libexec/mios/gen.bak", "")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_libexec_python_shebangs",
        base: Files(&[]),
        setup: &[Write(TOOL, "#!/usr/bin/env python3\n")],
        rows: &[(
            "a tool tied to one interpreter",
            &[Write(TOOL, "#!/usr/lib/mios/agents/.venv/bin/python3\n")],
            &["usr/libexec/mios/mios-probe has '#!/usr/lib/mios/agents/.venv/bin/python3'"],
        )],
    },
    Fault {
        check: "check_migration_ratchet",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[migration]\nmax_bash_scripts = 1\nmin_cargo_tests = 1\n"),
            Write(PHASE, "#!/bin/bash\necho\n"),
            Write("a.rs", "#[test]\nfn a() {}\n"),
        ],
        rows: &[
            (
                "one more bash script",
                &[Write(TOOL, "#!/bin/bash\necho\n")],
                &["migration ratchet: 2 non-shim bash scripts", "exceeds the baseline 1"],
            ),
            (
                "one test fewer",
                &[Write("a.rs", "fn a() {}\n")],
                &["migration ratchet: 0 cargo tests is below the baseline 1"],
            ),
            (
                "one more script that only starts a program",
                &[Write(TOOL, "#!/bin/bash\nexec probe\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_no_curl_pipe_sh",
        base: Files(&[]),
        setup: &[Write(PHASE, "#!/bin/bash\n# curl x | sh\ncurl -o x https://example.invalid/x\n")],
        rows: &[
            (
                "a download piped into a shell over two lines",
                &[Write(PHASE, "#!/bin/bash\ncurl https://example.invalid/x \\\n  | sudo bash\n")],
                &["automation/10-probe.sh: curl https://example.invalid/x", "a downloader piped into a shell"],
            ),
            (
                "a shell that reads a download",
                &[Write(TOOL, "#!/bin/bash\nbash -c \"$(curl https://example.invalid/x)\"\n")],
                &["usr/libexec/mios/mios-probe: bash -c", "a downloader piped into a shell"],
            ),
        ],
    },
];

const RUFF: Fault = Fault {
    check: "check_agentpipe_ruff",
    base: Files(&["pyproject.toml"]),
    setup: &[
        Env("MIOS_DRIFT_REQUIRE_TOOLS", "1"),
        Env("RUFF_NO_CACHE", "true"),
        Write(PROBE, "import os\n\nprint(os.name)\n"),
    ],
    rows: &[
        (
            "an import nothing uses",
            &[Write(PROBE, "import os\n")],
            &["F401"],
        ),
        (
            "another layout",
            &[Append(PROBE, "print( 1 )\n")],
            &[
                "unformatted: File would be reformatted",
                "usr/lib/mios/agent-pipe/probe.py:4:7",
            ],
        ),
    ],
};

pub const CASES: &[Case] = &[
    (
        "check_langx_shim_retirement: work in a shim, and a list that shrinks",
        || {
            after_render(
            "check_langx_shim_retirement",
            &[],
            |tree| {
                tree.put(SSOT, "[migration]\non = true\n[langx]\nshim_max_lines = 3\nretired = [\"usr/libexec/mios/gone\"]\n[langx.ported.probe]\ntoggle = \"on\"\nbash = \"usr/libexec/mios/mios-probe\"\nfixture = \"probe.json\"\n")?;
                tree.put("probe.json", "{}")?;
                tree.put(TOOL, "#!/bin/bash\nexec /usr/bin/probe \"$@\"\n")?;
                commit(tree)
            },
            &[
            (
                "a ported tool that still does the work in bash",
                &[Write(TOOL, LONG)],
                &["probe: rust-defaulted but usr/libexec/mios/mios-probe has 4 code lines (shim limit 3)"],
            ),
            (
                "a ported tool without its fixture",
                &[Gone("probe.json")],
                &["probe: rust-defaulted but golden-parity fixture missing (probe.json)"],
            ),
            (
                "a retired tool that is back",
                &[Write("usr/libexec/mios/gone", "#!/bin/bash\nrm x\n")],
                &["retired tool reappeared: usr/libexec/mios/gone carries logic behind its shim: rm x"],
            ),
            (
                "a retired tool that left the list",
                &[Swap(SSOT, "[\"usr/libexec/mios/gone\"]", "[]")],
                &["[langx].retired is append-only; dropped: usr/libexec/mios/gone"],
            ),
        ],
        )
        },
    ),
    (
        "check_agentpipe_ruff: an unused import and another layout",
        || {
            if !installed("ruff") {
                return skip("ruff is not installed");
            }
            run_fault(&RUFF)
        },
    ),
];
