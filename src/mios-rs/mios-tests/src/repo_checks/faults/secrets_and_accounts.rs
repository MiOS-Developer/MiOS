// AI-hint: Planted faults for the checks of the drift gate on secrets, accounts, the database schema and the Rust crates.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const SCHEMA: &str = "usr/share/mios/postgres/schema-init.sql";
const POD: &str = "usr/share/mios/k3s/probe.yaml";
/// Opaque to the check, and put together so that no scanner takes it for real.
macro_rules! fake_env {
    ($list:literal, $name:literal) => {
        concat!(
            "apiVersion: v1\nkind: Pod\nspec:\n  ",
            $list,
            ":\n  - name: fixture\n    env:\n    - name: ",
            $name,
            "\n      value: a1a1a1a1a1a1",
            "a1a1a1a1a1a1",
            "a1a1a1a1a1a1\n"
        )
    };
}

const SEARCH: &str = "usr/share/containers/systemd/mios-searxng.container";
const WEB_UI: &str = "usr/share/containers/systemd/mios-open-webui.container";
const HA: &str = "usr/lib/systemd/system/mios-ha-bootstrap.service";
const SECRETS_FILE: &str = "EnvironmentFile=/etc/mios/secrets.env";

const AGENTS: &str = "usr/lib/systemd/system/mios-agents.service";
const WRITES_MODEL: &str = r#"ExecStartPre=/bin/sh -c 'printf "MIOS_FRONTIER_LANE_B_MODEL=\"%%s\"\n" "$(/usr/libexec/mios/mios-toml-get frontier lane_b_model)" > /run/mios-agents-frontier.env'
"#;

const AUTORUN: &str = "usr/share/mios/ventoy/autorun/01-sysrescue-firstboot.sh";
const CAPABILITIES: &str = "usr/share/mios/ai/v1/capabilities.generated.json";

const BAKE: &str = "src/mios-rs/miosd/src/drift/bake.rs";
const BAKE_RUN: &str = r#"super::audit::native(ctx, "mios-bake-plan", &["--check"])"#;
const STUB: Do = Swap(
    BAKE,
    BAKE_RUN,
    "Verdict::Skip(\"NOT IMPLEMENTED: Bake plan\".into())",
);
const NOT_LISTED: &str =
    "check_bake_plan: an unimplemented check that is not on [drift.unimplemented].checks";

/// What the twinless Checks of miosd read.
const TWINLESS: Base = Files(&[
    SSOT,
    SCHEMA,
    "usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py",
]);
const BOUND_IMAGE: &[Do] = &[
    Write(
        "usr/share/containers/systemd/probe.container",
        "[Container]\nImage=example.invalid/probe:latest\n",
    ),
    Link(
        "usr/lib/bootc/bound-images.d/probe.container",
        "../../../share/containers/systemd/probe.container",
    ),
];

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_secret_handling",
        base: Files(&[]),
        setup: &[],
        rows: &[
            (
                "a credential in a manifest",
                &[Write(POD, fake_env!("containers", "FIXTURE_API_TOKEN"))],
                &["usr/share/mios/k3s/probe.yaml: Kubernetes env FIXTURE_API_TOKEN contains a credential-shaped literal <redacted>"],
            ),
            (
                "a password of an init container",
                &[Write(POD, fake_env!("initContainers", "FIXTURE_PASSWORD"))],
                &["usr/share/mios/k3s/probe.yaml: Kubernetes env FIXTURE_PASSWORD contains a credential-shaped literal <redacted>"],
            ),
            (
                "a digest is no credential",
                &[Write(POD, fake_env!("containers", "IMAGE_DIGEST"))],
                &[],
            ),
            (
                "a manifest that does not parse",
                &[Write(POD, "apiVersion: v1\nkind: Pod\nspec: [\n")],
                &["usr/share/mios/k3s/probe.yaml: cannot parse Kubernetes YAML"],
            ),
            (
                "secrets in the temporary folder",
                &[Write("tests/probe.ps1", "$SecretsFile = Join-Path $env:TEMP \"mios-secrets.env\"\n")],
                &["tests/probe.ps1: writes/reads secrets in plaintext"],
            ),
        ],
    },
    Fault {
        check: "check_credential_literals",
        base: Files(&[SSOT, ".gitignore", HA]),
        setup: &[],
        rows: &[
            (
                "a new literal in a rendered Quadlet that git ignores",
                &[Loose(SEARCH, "[Container]\nEnvironment=NEGATIVE_TEST_SECRET_KEY=hunter2\n")],
                &["mios-searxng.container:NEGATIVE_TEST_SECRET_KEY=hunter2"],
            ),
            (
                "a retired placeholder",
                &[Loose(WEB_UI, "[Container]\nEnvironment=RAG_OPENAI_API_KEY=sk-noop\n")],
                &["mios-open-webui.container:RAG_OPENAI_API_KEY=sk-noop"],
            ),
            (
                "a retired password in a unit",
                &[Swap(HA, SECRETS_FILE, "Environment=HA_PASSWORD=mios")],
                &["mios-ha-bootstrap.service:HA_PASSWORD=mios"],
            ),
        ],
    },
    Fault {
        check: "check_no_hardcode",
        base: Files(&[AUTORUN]),
        setup: &[],
        rows: &[(
            "a plaintext password for chpasswd",
            &[Append(AUTORUN, "echo \"Root:hardcodedpass\" | chpasswd\n")],
            &["01-sysrescue-firstboot.sh:", "PLAINTEXT-CHPASSWD: echo \"Root:hardcodedpass\" | chpasswd"],
        )],
    },
    Fault {
        check: "check_redact_coverage",
        base: Files(&[SSOT, SCHEMA, "usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py"]),
        setup: &[],
        rows: &[(
            "a table on neither list",
            &[Append(SCHEMA, "\nCREATE TABLE IF NOT EXISTS negative_test_sink (id int);\n")],
            &["schema table classified in NEITHER redact nor exempt: negative_test_sink"],
        )],
    },
    Fault {
        check: "check_protected_refs",
        base: Files(&[
            SSOT,
            "usr/libexec/mios/system-sync-env.sh",
            "usr/lib/mios/userenv.sh",
            "usr/lib/mios/mios_toml.py",
            "usr/share/mios/reference/alias-derivation.tsv",
            AGENTS,
        ]),
        setup: &[],
        rows: &[
            (
                "nothing writes the name any more",
                &[Swap(AGENTS, WRITES_MODEL, "")],
                &["mios-agents.service: ${MIOS_FRONTIER_LANE_B_MODEL} is left unbaked"],
            ),
            (
                "the line that sets the name is gone",
                &[Swap(AGENTS, "Environment=\"MIOS_FRONTIER_CLAUDE_EFFORT_FLAG=--effort {e}\"\n", "")],
                &["mios-agents.service: ${MIOS_FRONTIER_CLAUDE_EFFORT_FLAG} is left unbaked"],
            ),
            (
                "systemd expands the %s of the writer",
                &[Swap(AGENTS, "%%s", "%s")],
                &["mios-agents.service: ${MIOS_FRONTIER_LANE_B_MODEL} is left unbaked"],
            ),
        ],
    },
    Fault {
        check: "check_db_seed_coverage",
        base: Files(&[SSOT, SCHEMA, "usr/libexec/mios/seed-db-config.py"]),
        setup: &[],
        rows: &[
            (
                "a section the seeder does not know",
                &[Append(SSOT, "\n[unseeded_probe_section]\nkey = \"value\"\n")],
                &["section [unseeded_probe_section] is not handled by"],
            ),
            (
                "a section the seeder lists is gone",
                &[Swap(SSOT, "\n[mons_install]\n", "\n[mons.probe]\n")],
                &["'mons_install' is listed in SECTIONS but"],
            ),
        ],
    },
    Fault {
        check: "check_account_column_parity",
        base: Files(&[SCHEMA]),
        setup: &[],
        rows: &[(
            "a column is commented out",
            &[Swap(SCHEMA, "name        text UNIQUE NOT NULL", "-- name        text UNIQUE NOT NULL")],
            &["missing column(s) required by consumer projections: ['name']"],
        )],
    },
    Fault {
        check: "check_schema_consumers",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[schema]\nunconsumed = []\n"),
            Write(SCHEMA, "CREATE TABLE live (id int);\n-- consumer: live a.py\n"),
            Write("a.py", "t = \"live\"\n"),
        ],
        rows: &[(
            "a table with no reader and no writer",
            &[Append(SCHEMA, "CREATE TABLE IF NOT EXISTS orphan_probe (id bigint);\n")],
            &["orphan_probe has no reader and no writer declared"],
        )],
    },
    Fault {
        check: "check_structured",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "an unknown surface default",
                &[Swap(SSOT, "surface_default = \"clean\"", "surface_default = \"loud\"")],
                &["[observability] surface_default \"loud\" must be 'clean' or 'inline'"],
            ),
            (
                "a manifest that does not parse",
                &[Write("usr/share/mios/ai/v1/negprobe.json", "{")],
                &["ai/v1/negprobe.json:1: does not parse as JSON"],
            ),
            (
                "a tool whose schema file is gone",
                &[Gone("usr/lib/mios/tools/responses-api/mcp.json")],
                &["tools.json: \"mcp\" responses -> /usr/lib/mios/tools/responses-api/mcp.json is missing from the tree"],
            ),
        ],
    },
    Fault {
        check: "check_capability_manifest",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a verb is missing",
                &[Swap(CAPABILITIES, "\"name\": \"a2a_delegate\"", "\"name\": \"probe_gone\"")],
                &["+ verb:a2a_delegate (in SSOT, missing from committed)"],
            ),
            (
                "a truncated manifest",
                &[Write(CAPABILITIES, "{")],
                &["capabilities.generated.json:1: does not parse as JSON"],
            ),
        ],
    },
    Fault {
        check: "check_tool_safe_floor",
        base: Files(&[SSOT, "usr/share/mios/llamacpp/mios-llm-light.yaml"]),
        setup: &[],
        rows: &[(
            "a 4-bit cache",
            &[Swap(SSOT, "cpu_node_cache_type = \"q8_0\"", "cpu_node_cache_type = \"q4_0\"")],
            &["llamacpp.cpu_node_cache_type = \"q4_0\" is below the chat KV floor"],
        )],
    },
    Fault {
        check: "check_rust_categories",
        base: Whole,
        setup: &[],
        rows: &[(
            "a category without an owner",
            &[Append(SSOT, "\n[rust.categories.unowned_probe]\nowner = \"\"\n")],
            &["category 'unowned_probe' has no owner"],
        )],
    },
    Fault {
        check: "check_rust_test_coverage",
        base: Whole,
        setup: &[],
        rows: &[(
            "a crate without a test",
            &[
                Write("tools/native/untested_probe/Cargo.toml", "[package]\nname = \"untested_probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
                Write("tools/native/untested_probe/src/lib.rs", "pub fn dummy() {}\n"),
            ],
            &["tools/native/untested_probe ships 1 source line(s) and not one test"],
        )],
    },
    Fault {
        check: "check_target_languages",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "C++ files that git does not know",
            &[
                Loose("usr/libexec/mios/bogus_script.cpp", "// forbidden\n"),
                Loose("src/mios-portal/sneaky.cpp", "int main() {}\n"),
            ],
            &[
                "usr/libexec/mios/bogus_script.cpp: non-target language",
                "src/mios-portal/sneaky.cpp: non-target language",
                "src/mios-portal/sneaky.cpp: not an allowed file type in product tree",
            ],
        )],
    },
    Fault {
        check: "check_native_twinless",
        base: TWINLESS,
        setup: BOUND_IMAGE,
        rows: &[(
            "a vector table that no backfill covers",
            &[Append(SCHEMA, "\nCREATE TABLE IF NOT EXISTS neg_twinless_probe (id bigint PRIMARY KEY, emb vector(768));\n")],
            &["check_native_twinless: check_backfill_coverage: ", "Table 'neg_twinless_probe' has 'emb vector'"],
        ), (
            "an image that did not bind a container",
            &[Gone("usr/lib/bootc/bound-images.d/probe.container")],
            &["check_native_twinless: check_bound_images: ", "probe.container: no symlink in usr/lib/bootc/bound-images.d/"],
        )],
    },
    Fault {
        check: "check_unwired_tools",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a tool that nothing starts",
                &[Write("usr/libexec/mios/sec/planted_unwired.py", "print(\"sealed\")\n")],
                &["usr/libexec/mios/sec/planted_unwired.py: nothing starts it"],
            ),
            (
                "a listed tool that is gone",
                &[Swap(
                    SSOT,
                    "dirs  = [\"usr/libexec/mios/sec\"]\nfiles = [\n",
                    "dirs  = [\"usr/libexec/mios/sec\"]\nfiles = [\n  \"usr/libexec/mios/sec/planted_gone.py\",\n",
                )],
                &["[security.unwired].files lists usr/libexec/mios/sec/planted_gone.py"],
            ),
        ],
    },
    Fault {
        check: "check_drift_stubs",
        base: Files(&[SSOT, BAKE]),
        setup: &[],
        rows: &[
            (
                "a stub that claims a pass",
                &[Swap(BAKE, BAKE_RUN, "Verdict::Pass(\"Bake plan check passed\".into())")],
                &["check_bake_plan: run() never consults"],
            ),
            ("a stub off the register", &[STUB], &[NOT_LISTED]),
            (
                "a raised ceiling does not hide it",
                &[STUB, Swap(SSOT, "max_unimplemented = 0", "max_unimplemented = 999")],
                &[NOT_LISTED],
            ),
            (
                "a registered stub at an exact ceiling",
                &[
                    STUB,
                    Swap(
                        SSOT,
                        "max_unimplemented = 0\nchecks = []",
                        "max_unimplemented = 1\nchecks = [\"check_bake_plan\"]",
                    ),
                ],
                &[],
            ),
            (
                "no ceiling",
                &[Swap(SSOT, "max_unimplemented = 0\n", "")],
                &["[drift.unimplemented].max_unimplemented is absent"],
            ),
        ],
    },
];

pub const CASES: &[Case] = &[(
    "check_native_twinless: it says what it ran, and no miosd to run is a violation",
    || {
        let tree = Tree::new(&TWINLESS, &[BOUND_IMAGE])?;
        let ran = tree.gate("check_native_twinless")?;
        has(&ran.out, &["3 twinless native Check(s) ran here"])?;
        // Tree::gate takes a missing program for a reason to skip.
        run("bash")
            .args([GATE, "check_native_twinless"])
            .env("MIOS_DRIFT_CHECK_ROOT", tree.root())
            .env("MIOS_NATIVE_BIN_DIR", tree.root())
            .refused("VIOLATION: check_native_twinless: miosd is not built")?;
        Ok(())
    },
)];
