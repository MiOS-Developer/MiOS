// AI-hint: Planted faults for the checks of the drift gate on projections.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const NAMESPACE: &str = "usr/share/mios/k3s-workloads/00-namespace.yaml";
const DISPATCH: &str = "tools/native/mios-gen/src/main.rs";
const PLANTED: &str = "tools/native/mios-gen/src/planted_surface.rs";
const RULE: &str = "usr/lib/udev/rules.d/99-mios-usb-storage-power.rules";
const TO_TOML: &str = "usr/libexec/mios/materialize-config-toml.py";
const TEMPLATES: &str = "usr/share/mios/templates/";
const PIPE_MAP: &str = "usr/share/mios/pipe-boundaries.manifest.json";
const LINT: &str = "automation/97-ssot-lint.sh";
const LINT_FILES: Base = Files(&[
    LINT,
    "automation/lib/globals.sh",
    "tools/lib/userenv.sh",
    "usr/share/mios/quickshell/PortalData.qml",
    "usr/share/mios/reference/env-baseline.txt",
]);

/// A registry over one unit generator and one mios-gen module that a sync step reaches.
const COVERAGE: Do = Write(
    SSOT,
    r#"[laws.projection_registry]
surfaces = [
  { generator = "tools/native/mios-unit-gen/src/lib.rs", check = "check_blade_karg", output = "x.toml" },
  { generator = "tools/native/mios-gen/src/render.rs", check = "check_manpages", output = "usr/share/man/" },
]
sync_tool = "mios-gen"
sync_dispatch = "tools/native/mios-gen/src/main.rs"
generator_globs = ["tools/gen-*.py", "tools/native/mios-unit-gen/src/lib*.rs"]
exempt = []
max_exempt = 0
[[generation.sync.steps]]
id = "manpages"
calls = [{ tool = "mios-gen", args = ["render-manpages", "--root", "{root}"] }]
"#,
);
const MODULE: Do = Write(
    PLANTED,
    "pub fn run() { let _ = std::fs::write(\"usr/share/mios/planted.txt\", \"x\"); }\n",
);
const STEP: Do = Append(
    SSOT,
    "[[generation.sync.steps]]\nid = \"planted.surface\"\ncalls = [{ tool = \"mios-gen\", args = [\"planted-surface\", \"--root\", \"{root}\"] }]\n",
);
const VARIANT: Do = Swap(
    DISPATCH,
    "Commands {\n",
    "Commands {\n    PlantedSurface,\n",
);
const ARM: Do = Append(
    DISPATCH,
    "fn n(c: Commands) { if let Commands::PlantedSurface = c { planted_surface::run() } }\n",
);
const UNREGISTERED: &str =
    "generator 'tools/native/mios-gen/src/planted_surface.rs' writes into the tree but is on neither";
const PYTHON: Do = Write(
    "tools/gen-planted-surface.py",
    "#!/usr/bin/env python3\nopen(\"usr/share/mios/planted.txt\", \"w\").write(\"x\")\n",
);
const PYTHON_UNREGISTERED: &str =
    "generator 'tools/gen-planted-surface.py' writes into the tree but is on neither";
const ONE_EXEMPT: Do = Swap(SSOT, "max_exempt = 0", "max_exempt = 1");

/// The check runs a native generator, so it must fail, and say why, when that is not built.
const fn unbuilt(check: &'static str) -> Fault {
    Fault {
        check,
        base: Whole,
        setup: &[],
        rows: &[(
            "without its native generator",
            &[Env("MIOS_NATIVE_BIN_DIR", "<root>/none")],
            &["native mios-gen is required"],
        )],
    }
}

pub const FAULTS: &[Fault] = &[
    unbuilt("check_roadmap_index"),
    unbuilt("check_guacamole_consistency"),
    unbuilt("check_pipeline_numbering"),
    unbuilt("check_ports_category_schema"),
    unbuilt("check_globals_generated"),
    unbuilt("check_ai_manifests_fresh"),
    unbuilt("check_manpages"),
    unbuilt("check_adr_index"),
    unbuilt("check_metal_vs_hosted"),
    unbuilt("check_desktop_launchers"),
    unbuilt("check_tmux_theme"),
    unbuilt("check_btop_theme"),
    unbuilt("check_fastfetch"),
    Fault {
        // The file is rendered, and the check asks for it first.
        setup: &[Write(PIPE_MAP, "{}\n")],
        ..unbuilt("check_pipe_boundaries")
    },
    Fault {
        check: "check_edge_generators",
        base: Whole,
        setup: &[],
        rows: &[(
            "without its native generator",
            &[
                Program("none/mios-install", "#!/bin/sh\nexit 1\n"),
                Env("MIOS_NATIVE_BIN_DIR", "<root>/none"),
            ],
            &["native mios-gen is required"],
        )],
    },
    Fault {
        check: "check_projection_registry",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a check that does not exist",
                &[Swap(
                    SSOT,
                    "check = \"check_dotfiles_projection\"",
                    "check = \"check_nonexistent_proj_check\"",
                )],
                &["Projection check function 'check_nonexistent_proj_check' missing from 98-drift-checks.sh"],
            ),
            (
                "a generator that is not on disk",
                &[Swap(SSOT, "src/pod_quadlets.rs\"", "src/pod_quadlets_planted.rs\"")],
                &["Projection generator 'tools/native/mios-gen/src/pod_quadlets_planted.rs' missing from disk"],
            ),
            (
                "a manifest that does not say what it is",
                &[Swap(NAMESPACE, "kind: Namespace\n", "")],
                &["usr/share/mios/k3s-workloads/00-namespace.yaml: document 1 has no kind"],
            ),
            (
                "a line of wsl.conf that assigns nothing",
                &[Append("usr/lib/wsl.conf", "stray line with no assignment\n")],
                &[
                    "usr/lib/wsl.conf: line ",
                    "neither a section, a comment nor key=value: 'stray line with no assignment'",
                ],
            ),
        ],
    },
    Fault {
        check: "check_projection_registry",
        base: Files(&["automation/98-drift-checks.sh"]),
        setup: &[Write(
            SSOT,
            r#"[laws.projection_registry]
max_consumer_exempt = 0
surfaces = [{ generator = "automation/98-drift-checks.sh", check = "check_wsl_conf_reference", output = "none", consumer = "empty-set", consumer_paths = ["usr/share/mios/k3s-workloads/planted-*.yaml"] }]
[laws.projection_registry.consumers.empty-set]
kind = "empty-set"
"#,
        )],
        rows: &[
            (
                "a file in a set declared empty",
                &[Write("usr/share/mios/k3s-workloads/planted-empty-set.yaml", "")],
                &["is declared empty but usr/share/mios/k3s-workloads/planted-empty-set.yaml exists"],
            ),
            (
                "a file beside a set declared empty",
                &[Write("usr/share/mios/k3s-workloads/other.yaml", "")],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_projection_coverage",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a new generator in the shipped tree",
                &[PYTHON],
                &[PYTHON_UNREGISTERED],
            ),
            (
                "a new module behind the shipped sync steps",
                &[MODULE, STEP, VARIANT, ARM],
                &[UNREGISTERED],
            ),
        ],
    },
    Fault {
        check: "check_projection_coverage",
        base: Files(&["automation/98-drift-checks.sh"]),
        setup: &[
            COVERAGE,
            Write(
                DISPATCH,
                "enum Commands {\n    RenderManpages,\n}\nfn main() { match c { Commands::RenderManpages => render::run() } }\n",
            ),
            Write("tools/native/mios-gen/src/render.rs", ""),
            Write("tools/native/mios-unit-gen/src/lib.rs", ""),
        ],
        rows: &[
            ("a module that no sync step reaches", &[MODULE], &[]),
            (
                "a sync step with a command that is not there",
                &[MODULE, STEP],
                &["step 'planted.surface' calls `mios-gen planted-surface`, which tools/native/mios-gen/src/main.rs does not dispatch"],
            ),
            (
                "a sync step that reaches an unregistered module",
                &[MODULE, STEP, VARIANT, ARM],
                &[UNREGISTERED],
            ),
            (
                "a sync step that only compares",
                &[MODULE, STEP, VARIANT, ARM, Swap(SSOT, "\"planted-surface\", ", "\"planted-surface\", \"--check\", ")],
                &[],
            ),
            (
                "an unregistered script beside it",
                &[MODULE, STEP, VARIANT, ARM, PYTHON],
                &[UNREGISTERED, PYTHON_UNREGISTERED],
            ),
            (
                "a raised ceiling hides nothing",
                &[MODULE, STEP, VARIANT, ARM, Swap(SSOT, "max_exempt = 0", "max_exempt = 999")],
                &[UNREGISTERED],
            ),
            (
                "an exemption without a reason",
                &[
                    MODULE,
                    STEP,
                    VARIANT,
                    ARM,
                    ONE_EXEMPT,
                    Swap(SSOT, "\nexempt = []", "\nexempt = [{ generator = \"tools/native/mios-gen/src/planted_surface.rs\", reason = \"\" }]"),
                ],
                &["exempt generator 'tools/native/mios-gen/src/planted_surface.rs' carries no `reason`"],
            ),
            (
                "an exemption with a reason",
                &[
                    MODULE,
                    STEP,
                    VARIANT,
                    ARM,
                    ONE_EXEMPT,
                    Swap(SSOT, "\nexempt = []", "\nexempt = [{ generator = \"tools/native/mios-gen/src/planted_surface.rs\", reason = \"a planted module\" }]"),
                ],
                &[],
            ),
            (
                "a pattern that no longer covers a registered generator",
                &[Swap(SSOT, "src/lib*.rs", "src/lib_planted*.rs"), PYTHON],
                &["'tools/native/mios-unit-gen/src/lib.rs' is on the registry and sits in a directory the discovery globs claim, but no glob matches it"],
            ),
            (
                "patterns that match nothing",
                &[Swap(SSOT, "\"tools/gen-*.py\", \"tools/native/mios-unit-gen/src/lib*.rs\"", "\"tools/generate-*.py\"")],
                &["the 1 discovery glob(s) matched no file"],
            ),
            (
                "a row with a check that does not exist",
                &[Swap(SSOT, "check_manpages", "check_manpages_planted")],
                &["names check 'check_manpages_planted', which is not defined in automation/98-drift-checks.sh"],
            ),
            (
                "a row that does not say what it writes",
                &[Swap(SSOT, "output = \"x.toml\"", "output = \"\"")],
                &["registered generator 'tools/native/mios-unit-gen/src/lib.rs' (check 'check_blade_karg') declares no `output`"],
            ),
            (
                "no scope for the sync steps",
                &[Swap(SSOT, "sync_dispatch = \"tools/native/mios-gen/src/main.rs\"\n", "")],
                &["[laws.projection_registry].sync_tool / .sync_dispatch are absent"],
            ),
        ],
    },
    Fault {
        check: "check_projection_self_checks",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a rendered file edited by hand",
                &[Append(RULE, "# hand edit\n")],
                &[
                    "row 'tools/native/mios-gen/src/usb_storage.rs::check_projection_self_checks' (usr/lib/udev/rules.d/99-mios-usb-storage-power.rules)",
                    "99-mios-usb-storage-power.rules is stale",
                ],
            ),
            (
                "a row with nothing to run",
                &[Swap(
                    SSOT,
                    ", self_check = { tool = \"mios-gen\", args = [\"render-usb-storage\", \"--root\", \"{root}\", \"--check\"] }",
                    "",
                )],
                &["row 'tools/native/mios-gen/src/usb_storage.rs::check_projection_self_checks' names check_projection_self_checks but carries no `self_check`"],
            ),
        ],
    },
    Fault {
        check: "check_projector_coverage",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "an artifact that no surface claims",
                &[Swap(SSOT, "\"etc/btop\", \"etc/cockpit\"", "\"etc/btop-neg-probe\", \"etc/cockpit\"")],
                &["etc/btop-neg-probe: no [dotfiles.registry.*] surface claims this projected artifact"],
            ),
            (
                "a producer that stands alone",
                &[Swap(SSOT, "\"automation/77-composefs-verity.sh\" = \"task_2025\"\n", "")],
                &["automation/77-composefs-verity.sh: renders standalone; it must hand off to"],
            ),
        ],
    },
    Fault {
        check: "check_renderer_gate_coverage",
        base: Files(&["automation/98-drift-checks.sh", "automation/75-kargs-render.sh"]),
        setup: &[],
        rows: &[(
            "a renderer without a check",
            &[Program("automation/99-bogus-render.sh", "#!/usr/bin/env bash\necho \"Bogus render\"\n")],
            &["no corresponding projection check in 98-drift-checks.sh: 99-bogus-render.sh"],
        )],
    },
    Fault {
        check: "check_drift_projection",
        base: Files(&[TO_TOML, "usr/libexec/mios/seed-db-config.py"]),
        setup: &[Write(
            SSOT,
            r#"[a2a]
web = 8080
[verbs.echo]
sig = "echo(text)"
[packages.base]
pkgs = ["a", "b"]
[packages.dev_overlay]
sections = ["base"]
[security.secret_keys]
keys = []
[materialize.projectors.config-toml]
script = "usr/libexec/mios/materialize-config-toml.py"
db_tables = ["config_kv", "package_set", "verb", "domain_verb"]
"#,
        )],
        rows: &[
            (
                "a section the database loses",
                &[Append(SSOT, "[negprobe_unseeded]\nx = 1\n")],
                &["drift in the materialized artifact at negprobe_unseeded: SSOT table -> absent"],
            ),
            (
                "a table that is not registered",
                &[Swap(SSOT, "\"verb\", \"domain_verb\"]", "\"verb\"]")],
                &["[materialize.projectors.config-toml].db_tables is"],
            ),
            (
                "another program in its place",
                &[Gone(TO_TOML), Write(TO_TOML, "#!/bin/sh\n")],
                &["usr/libexec/mios/materialize-config-toml.py: no link to miosd"],
            ),
        ],
    },
    Fault {
        check: "check_generator_host_parity",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[laws.projection_registry]\nsurfaces = [{ generator = \"tools/negprobe_projector.py\" }]\n",
            ),
            Write("tools/negprobe_projector.py", "import json\n"),
            Write("tools/generate-probe.py", ""),
        ],
        rows: &[
            (
                "a match that differs between systems",
                &[Append("tools/negprobe_projector.py", "\nimport fnmatch\nfnmatch.fnmatch(\"x\", \"x\")\n")],
                &["tools/negprobe_projector.py uses non-portable fnmatch.fnmatch"],
            ),
            (
                "a listed generator that is not there",
                &[Lost("tools/generate-probe.py")],
                &["cannot read generator tools/generate-probe.py"],
            ),
        ],
    },
    Fault {
        check: "check_templates_compilation",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a template that does not parse",
                &[Append("usr/share/mios/templates/toml-config", "INVALID_SYNTAX_BOGUS {{\n")],
                &["compile-templates validation failed", "toml-config"],
            ),
            (
                "without its native generator",
                &[Env("MIOS_NATIVE_BIN_DIR", "<root>/none")],
                &["native mios-template-compile is required"],
            ),
        ],
    },
    Fault {
        check: "check_template_conformance",
        base: Whole,
        setup: &[],
        rows: &[(
            "no template types",
            &[Swap(SSOT, "\n[templates.", "\n[xtemplates.")],
            &["[templates] section in <root>/usr/share/mios/mios.toml is missing or empty"],
        )],
    },
    Fault {
        check: "check_ssot_lint_equivalence",
        base: LINT_FILES,
        setup: &[WIRED],
        rows: &[
            ("a Quadlet setting that nothing exports", &[DEAD_KEY], &[DEAD_KEY_NAMED]),
            (
                "a linter that finds nothing",
                &[
                    Program("bin/mios-ssot-lint", "#!/bin/sh\necho \"[97-ssot-lint] PASS\"\n"),
                    Env("MIOS_NATIVE_BIN_DIR", "<root>/bin"),
                ],
                &["97-ssot-lint passed a Quadlet placeholder no SSOT tier emits"],
            ),
        ],
    },
    Fault {
        check: "check_canonical_bools",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "a quoted bool in a verb",
            &[Swap(SSOT, "[verbs.sync_to_root]\n", "[verbs.sync_to_root]\nhidden = \"false\"\n")],
            &["non-canonical hidden value in verb 'sync_to_root': 'false' (must be true/false)"],
        )],
    },
];

// Split, so that no list of the settings in use takes these for one.
const WIRED: Do = Write(
    "usr/share/containers/systemd/wired.container",
    concat!(
        "[Container]\nEnvironment=PORT=${MIOS",
        "_PORTS_LLM_LIGHT}\n"
    ),
);
const DEAD_KEY: Do = Write(
    "usr/share/containers/systemd/fake-deadkey-test.container",
    concat!(
        "[Container]\nImage=docker.io/library/alpine:latest\nExec=/bin/sh -c \"${MIOS",
        "_FAKE_DEADKEY_UNWIRED_VAR:-false}\"\n"
    ),
);
const DEAD_KEY_NAMED: &str = concat!("dead key $MIOS", "_FAKE_DEADKEY_UNWIRED_VAR");

/// The linter on its own, on a tree.
fn lint(tree: &Tree) -> Run {
    run("bash")
        .args([LINT])
        .env("MIOS_NATIVE_BIN_DIR", programs())
        .env("MIOS_SSOT_LINT_ROOT", tree.root())
}

pub const CASES: &[Case] = &[
    (
        "97-ssot-lint: a Quadlet setting that nothing exports",
        || {
            let wired = lint(&Tree::new(&LINT_FILES, &[&[WIRED]])?).ok()?;
            has(&wired, &["checked 1 placeholder(s); 0 orphan(s)"])?;
            lint(&Tree::new(&LINT_FILES, &[&[WIRED, DEAD_KEY]])?).refused(DEAD_KEY_NAMED)?;
            Ok(())
        },
    ),
    (
        "97-ssot-lint: the rendered Quadlets use wired settings only",
        || has(&lint(&Tree::new(&Rendered, &[])?).ok()?, &["; 0 orphan(s)"]),
    ),
    (
        "check_projection_registry: a ruleset names an account the image lacks",
        || {
            if !installed("nft") {
                return skip("nft is not installed");
            }
            let check =
                |changes: &[Do]| Tree::new(&Whole, &[changes])?.gate("check_projection_registry");
            lacks(&check(&[])?.out, &["egress.nft"])?;
            let ruleset = "usr/share/mios/security/egress.nft";
            let done = check(&[Swap(ruleset, "\"mios-ai\"", "\"mios-none\"")])?;
            assert_ne!(done.code, 0);
            has(
                &done.out,
                &["consumer 'nft' rejected", "User does not exist"],
            )
        },
    ),
    (
        "check_projection_self_checks: the generator is not built",
        || {
            let tree = Tree::new(&Whole, &[])?;
            symlink(programs().join("mios-gate"), tree.root().join("mios-gate"))?;
            let mut gate = run("bash").args([GATE, "check_projection_self_checks"]);
            for name in ["MIOS_DRIFT_CHECK_ROOT", "MIOS_NATIVE_BIN_DIR"] {
                gate = gate.env(name, tree.root());
            }
            gate.refused("could not run: tool 'mios-gen' is not built")?;
            Ok(())
        },
    ),
    (
        "check_template_conformance: a scaffold of every type, and one without its header",
        || {
            let templates = setting(&["templates"]).as_table().unwrap();
            // The check also looks for the program behind each generated type.
            let generators = templates.values().filter_map(|kind| kind.get("generator"));
            let generators: Vec<&str> = generators.map(|path| path.as_str().unwrap()).collect();
            for (name, kind) in templates {
                let made = kind.get("scaffold").and_then(toml::Value::as_bool);
                if ["placeholders", "drift-check"].contains(&name.as_str()) || made == Some(false) {
                    continue;
                }
                let tree = Tree::new(
                    &Files(&[SSOT, "usr/libexec/mios/check-template-conformance"]),
                    &[],
                )?;
                for path in files(TEMPLATES).iter().chain(&generators) {
                    copy(&repo().join(path), &tree.root().join(path))?;
                }
                let new = miosd("mios-new").args([name.as_str(), "gen-probe"]);
                new.env("MIOS_TEMPLATES_DIR", repo().join(TEMPLATES))
                    .env("MIOS_DRIFT_CHECK_ROOT", tree.root())
                    .env("MIOS_THEME_ROOT", tree.root())
                    .ok()
                    .map_err(|e| format!("{name}: {e}"))?;
                let made = tree.git(&["status", "--porcelain", "-uall"])?;
                let new = |line: &str| line.starts_with("??") && !line.contains(TEMPLATES);
                assert!(made.lines().any(new), "{name} made nothing");
                tree.git(&["add", "-A", "-f"])?;
                let done = tree.gate("check_template_conformance")?;
                assert_eq!(done.code, 0, "{name}: {}", done.out);
                if name == "bash-tool" {
                    let tool = "usr/libexec/mios/mios-gen-probe";
                    let text = tree.text(tool);
                    let bare: Vec<&str> = text.lines().filter(|l| !l.contains("AI-hint")).collect();
                    assert_ne!(bare.len(), text.lines().count());
                    tree.put(tool, &(bare.join("\n") + "\n"))?;
                    let done = tree.gate("check_template_conformance")?;
                    assert_ne!(done.code, 0);
                    has(
                        &done.out,
                        &["usr/libexec/mios/mios-gen-probe: Missing AI-hint header"],
                    )?;
                }
            }
            Ok(())
        },
    ),
    ("check_template_conformance: no file to check", || {
        let empty = tempfile::tempdir()?;
        let check = || miosd("check-template-conformance").args(["--root".as_ref(), empty.path()]);
        check().ok()?;
        for (name, value) in [
            ("MIOS_STRICT", "1"),
            ("CI", "true"),
            ("MIOS_DRIFT_REQUIRE_TOOLS", "1"),
        ] {
            check().env(name, value).refused("no files to check")?;
        }
        Ok(())
    }),
];
