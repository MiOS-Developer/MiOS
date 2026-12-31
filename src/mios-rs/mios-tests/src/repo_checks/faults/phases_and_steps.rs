// AI-hint: Planted faults for the checks of the drift gate on phases and steps.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const WORKFLOW: &str = ".github/workflows/mios-ci.yml";
const PROVISIONER: &str = "usr/lib/systemd/system/mios-models-firstboot.service";
const TO_BUILD: &str = "usr/libexec/mios/materialize-build-ctx.py";
const FAKE_FIRSTBOOT: &str = "usr/libexec/mios/mios-fake-firstboot.sh";
const FAKE_LINT: &str = "automation/lint-dummy-skip-test.sh";
const UNLISTED: &str = "89-planted.sh: on disk but NOT in [build.phases].list";
const DEAD_LOOKUP: Do = Write(
    "automation/89-planted.sh",
    "#!/usr/bin/env bash\nif command -v mios-ssh-ca >/dev/null 2>&1; then :; fi\n",
);
const NOT_REGISTERED: &str =
    "automation/89-planted.sh has an unreachable dispatch gate and is not on the register";
const REGISTERED: Do = Swap(
    SSOT,
    "max_unreachable = 0\nunreachable = []",
    "max_unreachable = 1\nunreachable = [\"automation/89-planted.sh\"]",
);

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_phase_registry",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[build.phases]\nmax_unregistered = 0\nunregistered = []\nlist = [\n  { ordinal = \"56\", name = \"fonts\", script = \"56-fonts.sh\", fatal = true, apply_class = \"universal\" },\n]\n",
            ),
            Write(
                "automation/56-fonts.sh",
                "#!/usr/bin/env bash\n# MIOS_APPLY_CLASS=universal\n",
            ),
        ],
        rows: &[
            (
                "a phase script that build.sh never runs",
                &[Write("automation/89-planted.sh", "#!/usr/bin/env bash\ntrue\n")],
                &[UNLISTED],
            ),
            (
                "the same script under a raised ceiling",
                &[
                    Write("automation/89-planted.sh", "#!/usr/bin/env bash\ntrue\n"),
                    Swap(SSOT, "max_unregistered = 0", "max_unregistered = 999"),
                ],
                &[UNLISTED],
            ),
            (
                "a listed script that does not exist",
                &[Swap(SSOT, "56-fonts.sh", "56-fontsx.sh")],
                &["56-fontsx.sh: registered in [build.phases].list but absent from automation/"],
            ),
            (
                "an empty list is not a list without debt",
                &[Write(SSOT, "[build.phases]\nmax_unregistered = 0\nlist = []\n")],
                &["[build.phases].list is absent or empty"],
            ),
            (
                "a script header against the SSOT",
                &[Swap("automation/56-fonts.sh", "=universal", "=bake-only")],
                &["56-fonts.sh: header MIOS_APPLY_CLASS=bake-only disagrees with SSOT apply_class=universal"],
            ),
        ],
    },
    Fault {
        check: "check_firstboot_tier",
        base: Files(&[
            SSOT,
            "usr/lib/mios/bake/plan.d/firstboot.list",
            "usr/libexec/mios/mios-ai-firstboot",
        ]),
        setup: &[],
        rows: &[
            (
                "an image no token stands for",
                &[Append(
                    "usr/lib/mios/bake/plan.d/firstboot.list",
                    "docker.io/unmatched/bogus-image:latest\n",
                )],
                &["firstboot.list entry 'docker.io/unmatched/bogus-image:latest' matches no token"],
            ),
            (
                "a token without a reason",
                &[Swap(
                    SSOT,
                    "firstboot_tokens = [",
                    "firstboot_tokens = [\"bogustoken\", ",
                )],
                &["firstboot token 'bogustoken' has no justification"],
            ),
        ],
    },
    Fault {
        check: "check_firstboot_degrade_open",
        base: Files(&[
            "automation/firstboot/mios-xdg-setup.sh",
            "usr/libexec/mios/forge-firstboot.sh",
        ]),
        setup: &[],
        rows: &[
            (
                "a download that stops the first boot",
                &[Write(
                    FAKE_FIRSTBOOT,
                    "set -euo pipefail\ncurl -sfL https://example.invalid/payload.tar -o /tmp/payload.tar\n",
                )],
                &["mios-fake-firstboot.sh:2: does not degrade open (Law 12)"],
            ),
            (
                "a guard on another line does not cover the download",
                &[Write(
                    FAKE_FIRSTBOOT,
                    "set -euo pipefail\nrm -f /tmp/mios-fake-stale || true\ncurl -sfL https://example.invalid/payload.tar -o /tmp/payload.tar\n",
                )],
                &["mios-fake-firstboot.sh:3: does not degrade open (Law 12)"],
            ),
            (
                "a guarded download",
                &[Write(
                    FAKE_FIRSTBOOT,
                    "set -euo pipefail\ncurl -sfL https://example.invalid/payload.tar -o /tmp/payload.tar || true\n",
                )],
                &[],
            ),
        ],
    },
    Fault {
        check: "check_firstboot_provisioners",
        base: Files(&[
            PROVISIONER,
            "usr/libexec/mios/mios-models-firstboot",
            "src/mios-rs/mios-runtime/src/port/mios_models_firstboot.rs",
            "usr/lib/systemd/system-preset/90-mios.preset",
            "usr/lib/tmpfiles.d/50-mios.conf",
        ]),
        setup: &[],
        rows: &[(
            "a sentinel the fetcher never writes",
            &[Swap(
                PROVISIONER,
                "ConditionPathExists=!",
                "ConditionPathExists=!/var/lib/mios/.not-a-real-sentinel\n# ",
            )],
            &["mios-models-firstboot.service: gates on /var/lib/mios/.not-a-real-sentinel but the fetcher writes"],
        )],
    },
    Fault {
        check: "check_pipeline_numbering",
        base: Files(&[]),
        setup: &[
            Write(GATE, "#!/usr/bin/env bash\n# drift checks\n"),
            Write(
                "usr/share/mios/reference/pipeline-index.tsv",
                "# NN\tkind\tname\tfile\toneline\n98\tscript\tdrift-checks\tautomation/98-drift-checks.sh\tdrift checks\n",
            ),
        ],
        rows: &[(
            "a check number written by hand",
            &[Append(
                GATE,
                "\n# NEG-TEST [98-drift-checks]   (99) injected colliding label\n",
            )],
            &["1 hand-written check label reintroduced in 98-drift-checks.sh"],
        )],
    },
    Fault {
        check: "check_drift_build_catalog",
        base: Files(&[
            SSOT,
            TO_BUILD,
            "usr/libexec/mios/seed-db-config.py",
            "automation/firstboot/mios-cephfs-mount-setup.sh",
            "automation/firstboot/mios-conv-inference-setup.sh",
            "automation/firstboot/mios-xdg-setup.sh",
        ]),
        setup: &[],
        rows: &[
            (
                "a table missing from the register",
                &[Swap(
                    SSOT,
                    "db_tables = [\"package_set\", \"build_phase\", \"debloat_policy\", ",
                    "db_tables = [\"package_set\", \"build_phase\", ",
                )],
                &["[materialize.projectors.build-ctx].db_tables is"],
            ),
            (
                "no stage scripts to compare with",
                &[Gone("automation")],
                &["automation: missing, so the first-boot scripts are unknown"],
            ),
            (
                "another program in the materializer's place",
                &[Write(TO_BUILD, "#!/bin/sh\n")],
                &["usr/libexec/mios/materialize-build-ctx.py: no link to miosd"],
            ),
        ],
    },
    Fault {
        check: "check_build_tool_dispatch",
        base: Files(&[SSOT, "Containerfile", "automation/build.sh"]),
        setup: &[],
        rows: &[
            (
                "a PATH lookup that cannot resolve",
                &[DEAD_LOOKUP],
                &[NOT_REGISTERED],
            ),
            (
                "the same lookup under a raised ceiling",
                &[
                    DEAD_LOOKUP,
                    Swap(SSOT, "max_unreachable = 0", "max_unreachable = 999"),
                ],
                &[NOT_REGISTERED],
            ),
            ("a registered lookup", &[DEAD_LOOKUP, REGISTERED], &[]),
            (
                "a registered lookup that resolves now",
                &[DEAD_LOOKUP, REGISTERED, Write("usr/bin/mios-ssh-ca", "")],
                &["automation/89-planted.sh is on the register but has no unreachable gate"],
            ),
            (
                "no register is not a register without debt",
                &[Swap(
                    SSOT,
                    "[build.tool_dispatch]\n",
                    "[build.planted_elsewhere]\n",
                )],
                &["mios.toml is missing [build.tool_dispatch].max_unreachable"],
            ),
        ],
    },
    Fault {
        check: "check_smoke_manifest",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[packages.base]\npkgs = [\"bash\"]\n[testing]\nmin_smoke_components = 1\n[testing.smoke_components]\nshims = [\"usr/bin/mios\"]\n[testing.smoke_components.sections.base]\ncommands = [\"bash\"]\n",
            ),
            Program("usr/bin/mios", "#!/bin/sh\n"),
        ],
        rows: &[
            (
                "an overlay for no package section",
                &[Append(
                    SSOT,
                    "[testing.smoke_components.sections.zz-planted]\ncommands = [\"x\"]\n",
                )],
                &["sections.zz-planted] names 'zz-planted', no [packages] section"],
            ),
            (
                "a component the tree does not have",
                &[Swap(
                    SSOT,
                    "shims = [",
                    "shims = [\"usr/libexec/mios/non-existent-bogus-shim\", ",
                )],
                &["missing from repo: ['usr/libexec/mios/non-existent-bogus-shim']"],
            ),
        ],
    },
    Fault {
        check: "check_no_silent_tool_skips",
        base: Files(&[GATE]),
        setup: &[Env("MIOS_DRIFT_REQUIRE_TOOLS", "1")],
        rows: &[
            (
                "a skip on the line of the lookup",
                &[Program(
                    FAKE_LINT,
                    "#!/bin/bash\ncommand -v non_existent_tool || return 0\n",
                )],
                &[
                    "automation/lint-dummy-skip-test.sh:",
                    "2:command -v non_existent_tool || return 0",
                ],
            ),
            (
                "a skip in the block below the lookup",
                &[Program(
                    FAKE_LINT,
                    "#!/bin/bash\nif ! command -v shellcheck >/dev/null 2>&1; then\n    echo skip\n    exit 0\nfi\n",
                )],
                &[
                    "automation/lint-dummy-skip-test.sh:",
                    "2: if ! command -v shellcheck",
                ],
            ),
        ],
    },
    Fault {
        check: "check_skip_list_covered",
        base: Files(&[
            SSOT,
            WORKFLOW,
            "usr/lib/mios/agent-pipe/test_mios_gateway_queue.py",
        ]),
        setup: &[],
        rows: &[
            (
                "a skipped suite without a reason",
                &[Swap(
                    SSOT,
                    "[ci.globs.agent-pipe]\n",
                    "[ci.globs.agent-pipe]\nskip = [\"test_mios_gateway_queue.py\"]\n",
                )],
                &["[ci.globs.agent-pipe].skip carries no skip_reason"],
            ),
            (
                "a skipped suite that does not exist",
                &[Swap(
                    SSOT,
                    "[ci.globs.agent-pipe]\n",
                    "[ci.globs.agent-pipe]\nskip = [\"test_mios_no_such_suite.py\"]\nskip_reason = \"negative probe\"\n",
                )],
                &["[ci.globs.agent-pipe].skip names 'test_mios_no_such_suite.py', which is no"],
            ),
            (
                "a skip list inside a workflow",
                &[Append(WORKFLOW, "      # SKIP=negative-probe\n")],
                &["mios-ci.yml carries an inline SKIP= list"],
            ),
        ],
    },
    Fault {
        check: "check_soft_mode_not_committed",
        base: Files(&[WORKFLOW, "automation/build.sh", "Justfile"]),
        setup: &[],
        rows: &[(
            "a workflow that makes the gate soft",
            &[Append(WORKFLOW, "MIOS_DRIFT_CHECK_SOFT=1\n")],
            &[".github/workflows/mios-ci.yml: contains committed soft-mode override"],
        )],
    },
    Fault {
        check: "check_package_registry",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "a registry file while the feature is off",
            &[Write(
                "usr/share/mios/ai/v1/packages/registry.json",
                "{\"stale\": true}\n",
            )],
            &["package_registry is dormant in mios.toml [ai].package_registry but registry.json exists"],
        )],
    },
    Fault {
        check: "check_replaceme_mount_substitution",
        base: Files(&[SSOT, "Justfile", "config/artifacts/iso.toml"]),
        setup: &[],
        rows: &[(
            "a recipe that mounts the format recipe as it is",
            &[Append(
                "Justfile",
                "\nfake-raw-bib:\n    sudo podman run -v ./config/artifacts/iso.toml:/config.toml:ro bib\n",
            )],
            &["Recipe 'fake-raw-bib' mounts the [deploy.formats.iso] recipe 'iso.toml' raw"],
        )],
    },
    Fault {
        check: "check_converge_ssot",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[
            (
                "runtime LoRA on an engine that has none",
                &[Swap(
                    SSOT,
                    "\nvllm_allow_runtime_lora = false",
                    "\nvllm_allow_runtime_lora = true",
                )],
                &["[converge.inference].vllm_allow_runtime_lora=true but [ai].heavy_engine is"],
            ),
            (
                "a compression level that does not exist",
                &[Swap(
                    SSOT,
                    "\ncold_zstd_level        = ",
                    "\ncold_zstd_level        = 42 # ",
                )],
                &["[converge.memory].cold_zstd_level must be an integer 1..19, got: 42"],
            ),
            (
                "cold storage inside a tenants mount",
                &[Swap(
                    SSOT,
                    "\ncold_storage_dir       = ",
                    "\ncold_storage_dir       = \"/srv/tenants/neg/\" # ",
                )],
                &["[converge.memory].cold_storage_dir cannot sit inside a CephFS tenants mount"],
            ),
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
                &["check_converge_ssot: python3 is required under MIOS_DRIFT_REQUIRE_TOOLS=1 and is not installed"],
            ),
        ],
    },
    Fault {
        check: "check_deploy_plane",
        base: Files(&[
            SSOT,
            "usr/share/mios/ventoy/mios-kickstart.cfg",
            "usr/share/mios/ventoy/mios-oci-install.ks",
            "usr/share/mios/ventoy/ventoy.json",
        ]),
        setup: &[],
        rows: &[(
            "a kickstart that does not merge the root",
            &[Swap(
                "usr/share/mios/ventoy/mios-kickstart.cfg",
                "MIOS_FHS_TOTAL_ROOT_MERGE=1",
                "MIOS_FHS_TOTAL_ROOT_MERGE=0",
            )],
            &["mios-kickstart.cfg: no MIOS_FHS_TOTAL_ROOT_MERGE=1 export"],
        )],
    },
    Fault {
        check: "check_variant_registry",
        base: Files(&[
            SSOT,
            "docs/design/doc-mios-metal.md",
            "usr/share/doc/mios/adr/0008-mios-cat-unified-entry-and-minification.md",
            "usr/share/doc/mios/manual.md",
            "usr/share/doc/mios/ps5.md",
        ]),
        setup: &[],
        rows: &[(
            "a variant of an edition that does not exist",
            &[Swap(
                SSOT,
                "\nedition   = \"mios-xbox\"",
                "\nedition   = \"mios-nosuchedition\"",
            )],
            &["edition 'mios-nosuchedition' is not in [editions]"],
        )],
    },
];
pub const CASES: &[Case] = &[];
