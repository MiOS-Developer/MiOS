// AI-hint: Planted faults for the checks of the drift gate on generated files, copies in the installer repo and the template registries.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const TEMPLATE: &str = "usr/share/mios/templates/probe";
const SIBLING: Do = Env("MIOS_BOOTSTRAP_ROOT", "<root>/bootstrap");
const DOC: &str = "docs/probe.md";
const ATLAS: &str = "usr/share/doc/mios/reference/MiOS_Unified_Mesh_Models_Atlas.html";
const NAMESPACE: &str = "usr/share/mios/k3s-workloads/00-namespace.yaml";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_cross_repo_equivalence",
        base: Files(&[]),
        setup: &[
            SIBLING,
            Write(SSOT, "[dotfiles.cross_repo]\nenv = \"MIOS_BOOTSTRAP_ROOT\"\nsibling_candidates = []\ntoml_candidates = [\"probe.toml\"]\nregistry_table = \"dotfiles.registry\"\ntrees = [\"shared\"]\n"),
            Write("probe.toml", "[dotfiles.registry]\na = 1\n"),
            Write("bootstrap/probe.toml", "[dotfiles.registry]\na = 1\n"),
            Write("shared/a", "a\n"),
            Write("bootstrap/shared/a", "a\n"),
        ],
        rows: &[
            (
                "a file that differs, and one of its own",
                &[Append("shared/a", "b\n"), Write("bootstrap/shared/b", "")],
                &["DIVERGED shared/a: bytes differ", "DIVERGED shared/b: only in bootstrap"],
            ),
            (
                "another registry",
                &[Append("probe.toml", "b = 1\n")],
                &["DIVERGED [dotfiles.registry] differs"],
            ),
            (
                "a copy of what mios.git alone owns",
                &[Append(SSOT, "owner = \"mios.git\"\nreason = \"r\"\n")],
                &["DIVERGED shared: only mios.git owns it, but bootstrap has one"],
            ),
        ],
    },
    Fault {
        check: "check_templates_parity",
        base: Files(&[]),
        setup: &[
            SIBLING,
            Write(SSOT, "[templates.probe]\n"),
            Write("bootstrap/mios.toml", "[templates.probe]\n"),
            Write(TEMPLATE, "a\n"),
            Write("bootstrap/usr/share/mios/templates/probe", "a\n"),
        ],
        rows: &[
            (
                "a template that differs",
                &[Append(TEMPLATE, "b\n")],
                &["usr/share/mios/templates/probe bytes differ between the repos"],
            ),
            (
                "a type the other repo lacks",
                &[Append(SSOT, "[templates.other]\n")],
                &["[templates.other] only in mios.git"],
            ),
            (
                "a copy of a template that mios.git alone owns",
                &[Append(SSOT, "[templates_parity]\nowner = \"mios.git\"\nreason = \"r\"\n")],
                &["[templates.probe] is in mios-bootstrap, but only mios.git owns it"],
            ),
        ],
    },
    Fault {
        check: "check_generated_templates",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[templates.probe]\ngenerated = true\ngenerator = \"gen.sh\"\ngenerator_check = \"sh gen.sh {root} --check\"\n"),
            Write("gen.sh", "grep -q made \"$1/usr/share/mios/templates/probe\"\n"),
            Write(TEMPLATE, "made\n"),
        ],
        rows: &[
            (
                "a template edited by hand",
                &[Write(TEMPLATE, "edited\n")],
                &["[templates.probe] generated=true diverges from its generator (sh)"],
            ),
            (
                "no generator",
                &[Gone("gen.sh")],
                &["[templates.probe] generated=true: generator missing or not a file"],
            ),
        ],
    },
    Fault {
        check: "check_template_registry",
        base: Files(&["tools/lib/miosd.sh", "tools/lib/native.sh"]),
        setup: &[
            Write(SSOT, "[template_registry]\ncomment_styles = [\"#\"]\n[templates.probe]\nmatch = \"^a$\"\ncomment = \"#\"\n"),
            Write(TEMPLATE, ""),
        ],
        rows: &[
            (
                "a template nobody registered, and a type without one",
                &[Gone(TEMPLATE), Write("usr/share/mios/templates/other", "")],
                &[
                    "usr/share/mios/templates/other has no [templates.other] registry entry",
                    "[templates.probe] has no usr/share/mios/templates/probe entry",
                ],
            ),
            (
                "a pattern that matches anywhere",
                &[Swap(SSOT, "^a$", "a")],
                &["[templates.probe] match is not anchored ^...$: a"],
            ),
        ],
    },
    Fault {
        check: "check_dotfiles_registry_schema",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[versions]\nfedora = \"44\"\n[dotfiles.registry.probe]\ntemplate = \"a.tmpl\"\ntarget = \"a.out\"\n[dotfiles.registry.probe.apply.target]\nlinux = \"~/.a\"\n"),
            Write("a.tmpl", "a\n"),
            Write("a.out", "a\n"),
        ],
        rows: &[
            (
                "a file outside the home folder",
                &[Swap(SSOT, "~/.a", "/etc/passwd")],
                &["[dotfiles.registry.probe]", "apply.target"],
            ),
            (
                "a file that is not there",
                &[Lost("a.out")],
                &["absent on disk"],
            ),
            (
                "a name with a dot",
                &[Append(SSOT, "[dotfiles.registry.\"a.b\"]\ntemplate = \"a.tmpl\"\ntarget = \"a.out\"\n")],
                &["surface name \"a.b\" contains a '.'"],
            ),
        ],
    },
    Fault {
        check: "check_doc_metric_derivation",
        base: Files(&[]),
        setup: &[
            Write(SSOT, "[drift.doc_metrics]\nscan_roots = [\"docs\"]\n"),
            Write("tools/probe.sh", "a\nb\nc\nd\n"),
            Write(DOC, "`tools/probe.sh` (4 lines)\n"),
        ],
        rows: &[(
            "a length that is long past",
            &[Write(DOC, "`tools/probe.sh` (400 lines)\n")],
            &["docs/probe.md:1: tools/probe.sh claimed", "but has 4 lines"],
        )],
    },
    Fault {
        check: "check_wsl_conf_reference",
        base: Files(&["etc/wsl.conf", "usr/lib/wsl.conf"]),
        setup: &[Write(SSOT, "[generation.sync]\nunit_projections = []\n[[generation.sync.steps]]\nid = \"wsl.copy\"\ncopy = [\"etc/wsl.conf\", \"usr/lib/wsl.conf\"]\n")],
        rows: &[(
            "a line in one of the two",
            &[Append("usr/lib/wsl.conf", "# planted\n")],
            &["check_wsl_conf_reference: wsl.conf: ", "usr/lib/wsl.conf is not a copy of etc/wsl.conf"],
        )],
    },
];

/// Runs one projection of mios-gen on the tree.
fn generate(tree: &Tree, what: &str) -> Check {
    let make = native("mios-gen").env("MIOS_NATIVE_BIN_DIR", programs());
    make.args([what, "--root"]).args([tree.root()]).ok()?;
    Ok(())
}

pub const CASES: &[Case] = &[
    (
        "check_k3s_manifests: a manifest edited by hand and one of nobody",
        || {
            after_render(
                "check_k3s_manifests",
                &[SSOT, "usr/share/mios/templates/k3s-manifest"],
                |tree| generate(tree, "k3s"),
                &[
                    (
                        "an edit",
                        &[Append(NAMESPACE, "# planted\n")],
                        &["usr/share/mios/k3s-workloads/00-namespace.yaml is stale or missing"],
                    ),
                    (
                        "a file of its own",
                        &[Write("usr/share/mios/k3s-workloads/planted.yaml", "")],
                        &["usr/share/mios/k3s-workloads/planted.yaml is not rendered from the SSOT"],
                    ),
                ],
            )
        },
    ),
    ("check_mios_atlas: an edit in the generated block", || {
        after_render(
            "check_mios_atlas",
            &[SSOT, "VERSION", ATLAS],
            |tree| generate(tree, "atlas"),
            &[(
                "an edit",
                &[Swap(
                    ATLAS,
                    "window.MIOS_SSOT = {",
                    "window.MIOS_SSOT = {\"planted\": 1,",
                )],
                &["MiOS_Unified_Mesh_Models_Atlas.html has drifted from the SSOT"],
            )],
        )
    }),
];
