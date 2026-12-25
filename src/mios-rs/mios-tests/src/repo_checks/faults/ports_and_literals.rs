// AI-hint: Planted faults for the checks of the drift gate on ports and literals.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const AI_CONFIG: &str = "etc/mios/ai/probe.yaml";
const QUADLET: &str = "usr/share/containers/systemd/mios-probe.container";
const SERVICE: &str = "usr/lib/systemd/system/mios-probe.service";
const PROGRAM: &str = "usr/libexec/mios/probe";
/// A Justfile recipe that builds a disk image.
const ONE_CONFIG: &str = "\nprobe-bib:\n    sudo podman run -v ./c1.toml:/config.toml:ro {{BIB}}\n";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_container_ports",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[ports]\nstack_id = 0\nweb = 8300\n"),
            Write(QUADLET, "[Container]\nImage=x\n"),
        ],
        rows: &[
            (
                "a port typed by hand",
                &[Write(QUADLET, "[Container]\nPublishPort=127.0.0.1:8300:8300\n")],
                &["mios-probe.container:2: manual port literal 8300 for [ports].web; write ${MIOS_PORTS_WEB:-8300}"],
            ),
            (
                "a port behind a # that starts no comment",
                &[Write(QUADLET, "[Container]\nLabel=url=http://localhost/#/8300\n")],
                &["mios-probe.container:2: manual port literal 8300 for [ports].web"],
            ),
            (
                "a port from the settings",
                &[Write(QUADLET, "[Container]\nPublishPort=127.0.0.1:${MIOS_PORTS_WEB:-8300}:${MIOS_PORTS_WEB:-8300}\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_no_residual_placeholders",
        base: Files(&[SSOT, "usr/lib/mios/mios_toml.py", "usr/share/mios/reference/alias-derivation.tsv"]),
        setup: &[],
        rows: &[
            (
                "a variable that no setting exports",
                &[Write(SERVICE, "[Service]\nEnvironment=PORT=${MIOS_PORT_FOO:-8643}\n")],
                &["mios-probe.service:2: residual placeholder ${MIOS_PORT_FOO:-8643} (MIOS_PORT_FOO is not exported by the SSOT)"],
            ),
            (
                "any variable in a Quadlet",
                &[Write(QUADLET, "[Container]\nPublishPort=127.0.0.1:${MIOS_PORTS_AGENT_PIPE:-8700}:8700\n")],
                &["mios-probe.container:2: residual placeholder ${MIOS_PORTS_AGENT_PIPE:-8700} (residual placeholder in rendered/generated Quadlet unit)"],
            ),
            (
                "variables that systemd and the shell expand",
                &[Write(SERVICE, "[Service]\nEnvironmentFile=-/run/probe.env\nExecStart=/bin/sh -c 'echo $${MIOS_PORT_FOO} ${MIOS_RUNTIME_ONLY}'\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_dead_lane",
        base: Files(&[]),
        setup: &[],
        rows: &[
            (
                "the retired lane in a config",
                &[Write("etc/mios/ai/probe.json", "{\"url\": \"http://localhost:11434/v1\"}\n")],
                &["<root>/etc/mios/ai/probe.json", "retired :11434"],
            ),
            (
                "the retired lane in a comment",
                &[Write("etc/mios/ai/probe.json", "# http://localhost:11434/v1\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_ports_category_schema",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "a category moved onto another one",
            &[Swap(
                SSOT,
                "[ports.categories.webtools]\nbase    = 8800\n",
                "[ports.categories.webtools]\nbase    = 8700\n",
            )],
            &[
                "category band overlap: webtools [8700-",
                "port collision at 8700: agent_pipe, searxng",
            ],
        )],
    },
    Fault {
        check: "check_ports_bound",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[ports]\nweb = 8300\nspare = 8310\nunbound = [\"spare\"]\n"),
            Write(SERVICE, "[Service]\nEnvironment=PORT=${MIOS_PORTS_WEB}\n"),
        ],
        rows: &[
            (
                "a port that nothing binds",
                &[Swap(SSOT, "[ports]\n", "[ports]\nprobe = 8599\n")],
                &["port 'probe' is allocated but no Quadlet, unit or program references MIOS_PORT_PROBE"],
            ),
            (
                "a port in use that is registered as unbound",
                &[Swap(SSOT, "[\"spare\"]", "[\"web\", \"spare\"]")],
                &["port 'web' IS referenced now but still sits in [ports].unbound"],
            ),
        ],
    },
    Fault {
        check: "check_port_fallbacks",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[ports]\nweb = 8300\nstale_fallbacks = []\n"),
            Write(PROGRAM, "get(\"MIOS_PORTS_WEB\", \"8300\")\n"),
        ],
        rows: &[
            (
                "another port beside the name",
                &[Write(PROGRAM, "get(\"MIOS_PORTS_WEB\", \"8640\")\n")],
                &["usr/libexec/mios/probe pairs MIOS_PORT_WEB with 8640, SSOT says 8300"],
            ),
            (
                "another port in the second fallback",
                &[Write(PROGRAM, "int(get(\"MIOS_PORTS_WEB\", \"8300\") or 8641)\n")],
                &["usr/libexec/mios/probe pairs MIOS_PORT_WEB with 8641, SSOT says 8300"],
            ),
            (
                "another port beside the older name",
                &[Write(PROGRAM, "get(\"MIOS_WEB_PORT\", \"8650\")\n")],
                &["usr/libexec/mios/probe pairs MIOS_PORT_WEB with 8650, SSOT says 8300"],
            ),
            (
                "a registered fallback that is gone",
                &[Swap(SSOT, "stale_fallbacks = []", "stale_fallbacks = [\"usr/libexec/mios/gone:WEB\"]")],
                &["[ports].stale_fallbacks still lists 'usr/libexec/mios/gone:WEB'"],
            ),
        ],
    },
    Fault {
        check: "check_doc_port_scheme",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[ports]\nweb = 8300\ninner = 8888\n[dotfiles.registry.page]\ntarget = \"usr/lib/mios/page.js\"\n\
                 [docs]\nretired_ports = [8640, 8888, 11450]\nport_clean = [\"README.md\"]\nmax_retired_code_exemptions = 0\n\
                 retired_port_successors = { 8640 = \"web\", 8888 = \"inner\", 11450 = \"web\" }\n",
            ),
            Write("README.md", "The page is on [ports].web.\n"),
            Write("usr/lib/mios/page.js", "const ports = {\"web\":8300,\"inner\":8888};\n"),
        ],
        rows: &[
            (
                "a retired port in a document",
                &[Append("README.md", "\nA retired lane on `:11450` sneaks back in.\n")],
                &["retired port literal in README.md:3 (11450 is retired; use [ports].web): A retired lane"],
            ),
            (
                "a retired port in a script and in a Rust program",
                &[
                    Write("usr/libexec/mios/probe.sh", "// probe\nLEGACY_PORT=8640\n"),
                    Write("src/mios-rs/mios-runtime/src/port/probe.rs", "// probe\nLEGACY_PORT=8640\n"),
                ],
                &[
                    "retired port 8640 in code file usr/libexec/mios/probe.sh:2 ",
                    "retired port 8640 in code file src/mios-rs/mios-runtime/src/port/probe.rs:2 ",
                ],
            ),
            (
                "a retired port of its own in a rendered file",
                &[Append("usr/lib/mios/page.js", "const old = {\"web\":8640};\n")],
                &["retired port 8640 in code file usr/lib/mios/page.js:2 "],
            ),
        ],
    },
    Fault {
        check: "check_no_bare_port_literals",
        // It refuses a tree with too few programs.
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a retired port in Python, a script and a unit",
                &[
                    Write("usr/lib/mios/agent-pipe/mios_probe.py", "URL = \"http://127.0.0.1:11434/v1\"\n"),
                    Write("usr/libexec/mios/probe.sh", "#!/bin/sh\ncurl -fsS http://127.0.0.1:11434/v1/models\n"),
                    Write(SERVICE, "[Socket]\nListenStream=127.0.0.1:11434\n"),
                ],
                &[
                    "usr/lib/mios/agent-pipe/mios_probe.py:1: retired port 11434 in constant",
                    "usr/libexec/mios/probe.sh:2: retired port 11434 in code",
                    "usr/lib/systemd/system/mios-probe.service:2: retired port 11434 in unit directive",
                ],
            ),
            (
                "a retired port in a docstring",
                &[Write("usr/lib/mios/agent-pipe/mios_probe.py", "\"\"\"Retired: 11434.\"\"\"\n")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_no_hardcoded_ssot_literal",
        base: Files(&[]),
        setup: &[
            Write("automation/probe.sh", "echo ok\n"),
            Write("usr/share/mios/probe.sh", "echo ok\n"),
            Write(QUADLET, "[Container]\n"),
        ],
        rows: &[(
            "a Fedora version typed by hand",
            &[Write("automation/probe.sh", concat!("echo \"hardcoded fed", "ora-99\"\n"))],
            &["automation/probe.sh:1: hardcoded SSOT version literal"],
        )],
    },
    Fault {
        check: "check_retired_models",
        base: Files(&[]),
        setup: &[],
        rows: &[(
            "a retired model in a config",
            &[Write(AI_CONFIG, concat!("model: gem", "ma4\n"))],
            &["<root>/etc/mios/ai/probe.yaml", "retired model-id"],
        )],
    },
    Fault {
        check: "check_vendor_urls",
        base: Files(&[]),
        setup: &[Write(SSOT, "[ai]\nendpoint = \"http://localhost:8700/v1\"\n")],
        rows: &[
            (
                "a cloud address in a config",
                &[Write(AI_CONFIG, concat!("endpoint: https://api.open", "ai.com/v1\n"))],
                &["<root>/etc/mios/ai/probe.yaml", "a vendor cloud URL is hardcoded"],
            ),
            (
                "a cloud address in a comment",
                &[Write(AI_CONFIG, concat!("# endpoint: https://api.open", "ai.com/v1\n"))],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_vllm_name_canonical",
        base: Files(&[]),
        setup: &[
            Write("automation/probe.sh", "echo ok\n"),
            Write("usr/lib/mios/probe.sh", "echo ok\n"),
        ],
        rows: &[(
            "the long name of a lane variable",
            &[Write("usr/lib/mios/probe.sh", concat!("MIOS_AI_", "VLLM_SERVED_NAME=\"test\"\n"))],
            &["usr/lib/mios/probe.sh:1: legacy long-form inference variable"],
        )],
    },
    Fault {
        check: "check_service_urls",
        base: Files(&[]),
        setup: &[Write(
            SSOT,
            "[ports]\nweb = 8300\nlane = 8500\n[bootstrap]\nbootstrap_repo = \"https://git.test/x.git\"\n\
             [urls]\nweb = \"http://localhost:${MIOS_PORTS_WEB}/\"\nbootstrap_repo = \"${MIOS_BOOTSTRAP_REPO_URL}\"\n\
             non_addressable = [\"lane\"]\n",
        )],
        rows: &[
            (
                "a port with no address and no reason",
                &[Swap(SSOT, "[\"lane\"]", "[]")],
                &["port 'lane' has no canonical [urls] address and is not in [urls].non_addressable"],
            ),
            (
                "a reason for a port that does not exist",
                &[Swap(SSOT, "[\"lane\"]", "[\"lane\", \"ghost\"]")],
                &["[urls].non_addressable names 'ghost', which is not a [ports] key"],
            ),
            (
                "a database address",
                &[Swap(SSOT, "[urls]\n", "[urls]\ndsn = \"postgresql://u@localhost:5432/d\"\n")],
                &["[urls].dsn uses the postgresql scheme"],
            ),
            (
                "an address that no overlay can move",
                &[Append(SSOT, "[probe]\nendpoint = \"http://localhost:8500/v1\"\n")],
                &["probe.endpoint hardcodes :8500 instead of ${MIOS_PORTS_LANE}"],
            ),
        ],
    },
    Fault {
        check: "check_bib_single_config_invariant",
        base: Files(&[
            "Justfile",
            "config/artifacts/bib.toml",
            "config/artifacts/iso.toml",
            "config/artifacts/wsl2.toml",
        ]),
        setup: &[Append("Justfile", ONE_CONFIG)],
        rows: &[(
            "a recipe that mounts two configs",
            &[Swap(
                "Justfile",
                "-v ./c1.toml:/config.toml:ro",
                "-v ./c1.toml:/config.toml:ro -v ./c2.toml:/config.toml:ro",
            )],
            &["Recipe 'probe-bib' must mount exactly ONE /config.toml (found 2)"],
        )],
    },
];

/// Runs the hard-coded value lint on one unit, with the shipped list of exceptions.
fn lint_unit(unit: &str) -> Result<Done, Box<dyn Error>> {
    let mut security = toml::Table::new();
    let allowed = setting(&["security", "nohc_allowlist"]).clone();
    security.insert("nohc_allowlist".into(), allowed);
    let ssot = toml::Table::from_iter([("security".into(), security.into())]);
    let tree = Tree::new(&Files(&[]), &[])?;
    tree.put(SSOT, &toml::to_string(&ssot)?)?;
    tree.put(SERVICE, unit)?;
    tree.gate("check_no_hardcode")
}

const SCAN: &str = "tools/mios-cross-surface-scan";

/// Runs the scan for retyped settings on one document: its exit code and output.
fn scan(settings: &str, document: &str) -> Result<Done, Box<dyn Error>> {
    let tree = Tree::new(&Files(&[]), &[])?;
    tree.put("docs/page.md", document)?;
    tree.put("snap.env", settings)?;
    let snapshot = tree.root().join("snap.env");
    let scan = run("python3").args([SCAN, "--tsv", "--root"]);
    let scan = scan.args([tree.root()]).args(["--snapshot"]);
    scan.args([snapshot]).done()
}

const RETYPED: &str = "MIOS_PROBE_IMAGE=ghcr.io/probe/scan:edge\nMIOS_PROBE_VERSION=9.87.65\nMIOS_PROBE_BIND=127.0.0.1\n";

pub const CASES: &[Case] = &[
    ("check_no_hardcode: a bare port in a unit", || {
        let bare = [
            (
                "[Service]\nExecStart=/usr/bin/test --listen 127.0.0.1:8300\n",
                ":8300",
            ),
            // The list allows localhost:80, and only that.
            (
                "[Service]\nEnvironment=PROBE_URL=http://localhost:8090\n",
                "localhost:8090",
            ),
        ];
        for (unit, port) in bare {
            let done = lint_unit(unit)?;
            assert_ne!(done.code, 0, "{port} was accepted: {}", done.out);
            has(
                &done.out,
                &["mios-probe.service:2: HARDCODED-PORT/IP", port],
            )?;
        }
        let fine = [
            "# Operator directive 2026-05-15\n[Service]\nExecStart=/usr/bin/test --listen ${MIOS_PORTS_TEST:-8300}\n",
            "[Service]\nEnvironment=PROBE_URL=http://localhost:80\n",
        ];
        for unit in fine {
            let done = lint_unit(unit)?;
            assert_eq!(done.code, 0, "{unit} was refused: {}", done.out);
        }
        Ok(())
    }),
    (
        "mios-cross-surface-scan: a setting typed again in a document",
        || {
            let near = "19.87.650, 9.87.65.1, ghcr.io/probe/scan:edge-slim, 127.0.0.1\n";
            let marked = "ghcr.io/probe/scan:edge <!-- ssot-literal-ok: upstream example -->\n";
            for document in [near, marked] {
                let done = scan(RETYPED, document)?;
                assert_eq!(done.code, 0, "{document} was refused: {}", done.out);
            }
            let done = scan(RETYPED, "pull ghcr.io/probe/scan:edge then pin 9.87.65\n")?;
            assert_eq!(done.code, 1, "{}", done.err);
            has(
                &done.out,
                &[
                    "docs/page.md\t1\timage\tMIOS_PROBE_IMAGE\tghcr.io/probe/scan:edge\n",
                    "docs/page.md\t1\tversion\tMIOS_PROBE_VERSION\t9.87.65\n",
                ],
            )?;
            let done = scan("", near)?;
            assert_eq!(done.code, 2, "nothing to compare with: {}", done.out);
            has(&done.err, &["nothing to compare against"])
        },
    ),
];
