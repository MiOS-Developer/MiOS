// AI-hint: Planted faults for the checks of the drift gate on media and installers.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const JUSTFILE: &str = "Justfile";
const INSTALLER: &str = "tools/install.sh";
const FHS_INSTALLER: &str = "automation/install-fhs.sh";
const STAGER: &str = "usr/libexec/mios/mios-stage-oci-archive";
const KICKSTART: &str = "usr/share/mios/ventoy/mios-kickstart.cfg";
const OCI_KICKSTART: &str = "usr/share/mios/ventoy/mios-oci-install.ks";
const BIB: &str = "config/artifacts/bib.toml";
const ISO: &str = "config/artifacts/iso.toml";
const WSL2: &str = "config/artifacts/wsl2.toml";
const WIN11: &str = "tools/win11-secureboot-template.xml";
const V2V: &str = "usr/libexec/mios/mios-v2v-import";
const SBOM_MODELS: &str = "usr/share/mios/artifacts/sbom/models.tsv";
const UNINSTALLER: &str = "Uninstall-MiOS.ps1";
const SFT: &str = "var/lib/mios/training/sft.jsonl";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_oci_archive_path",
        base: Files(&[
            SSOT,
            INSTALLER,
            STAGER,
            "installation/mios-common.sh",
            "installation/mios-common.ps1",
        ]),
        setup: &[],
        rows: &[(
            // The key's name survives in a comment and in a message.
            "the stager writes a literal archive and no longer reads the key",
            &[
                Swap(
                    STAGER,
                    "\nARCHIVE_REL=\"$(ssot_field_data image_archive)\"\n",
                    "\nARCHIVE_REL=\"mios-latest.tar\"  # was [field.data_partition].image_archive\n",
                ),
                Swap(
                    STAGER,
                    "\nDEST_TAR=\"$DATA_MP/$ARCHIVE_REL\"\n",
                    "\nDEST_TAR=\"/mnt/mios-repo/mios-latest.tar\"\n",
                ),
            ],
            &[
                "mios-stage-oci-archive does not read [field.data_partition].image_archive",
                "mios-stage-oci-archive writes the literal archive path /mnt/mios-repo/mios-latest.tar",
            ],
        )],
    },
    Fault {
        check: "check_kickstart_shell_syntax",
        base: Files(&[KICKSTART, ISO]),
        setup: &[],
        rows: &[
            (
                "a %post script that does not parse",
                &[Append(
                    KICKSTART,
                    "%post\nif [ true ]; then\n  echo \"Missing fi\"\n%end\n",
                )],
                &["mios-kickstart.cfg: embedded %post shell failed bash -n syntax check"],
            ),
            (
                "the kickstart deleted",
                &[Lost(KICKSTART)],
                &["mios-kickstart.cfg is tracked but missing from the worktree"],
            ),
        ],
    },
    Fault {
        check: "check_offline_install_invariant",
        base: Files(&[INSTALLER, OCI_KICKSTART]),
        setup: &[],
        rows: &[(
            "the offline installer pulls an image",
            &[Append(INSTALLER, "podman pull localhost/x:latest\n")],
            &["network pull in an offline installer: podman pull"],
        )],
    },
    Fault {
        check: "check_installer_family_roles",
        base: Files(&[INSTALLER, "automation/install.sh", FHS_INSTALLER]),
        setup: &[],
        rows: &[
            (
                "two installers claim one role",
                &[Swap(
                    FHS_INSTALLER,
                    "MIOS_INSTALLER_ROLE=fhs-overlay-installer",
                    "MIOS_INSTALLER_ROLE=bootc-baremetal-disk-installer",
                )],
                &["automation/install-fhs.sh: duplicate # MIOS_INSTALLER_ROLE=bootc-baremetal-disk-installer, already declared by tools/install.sh"],
            ),
            (
                "a tracked installer deleted",
                &[Lost(FHS_INSTALLER)],
                &["automation/install-fhs.sh: tracked installer is absent from the worktree"],
            ),
        ],
    },
    Fault {
        check: "check_bib_configs_projection",
        base: Files(&[SSOT, BIB, ISO]),
        setup: &[],
        rows: &[(
            "a hand-edited disk size",
            &[Swap(BIB, "minsize = \"80 GiB\"", "minsize = \"999 GiB\"")],
            &["GiB): config/artifacts/bib.toml", "-minsize = \"999 GiB\""],
        )],
    },
    Fault {
        check: "check_bib_rootfs_label_policy",
        base: Files(&[JUSTFILE]),
        setup: &[],
        rows: &[
            (
                "an image-builder recipe without --rootfs",
                &[Append(
                    JUSTFILE,
                    "\nnegprobe-bib:\n    podman run bootc-image-builder build --type raw localhost/x\n",
                )],
                &["Recipe 'negprobe-bib' calls BIB without mandatory --rootfs flag"],
            ),
            (
                "an image-builder recipe with an unapproved filesystem",
                &[Append(
                    JUSTFILE,
                    "\nnegprobe-bib:\n    {{BIB}} build --type raw --rootfs vfat localhost/x\n",
                )],
                &["Recipe 'negprobe-bib' uses unapproved or missing rootfs type 'vfat'"],
            ),
        ],
    },
    Fault {
        check: "check_repo_partition_label_ssot",
        base: Files(&[
            SSOT,
            INSTALLER,
            KICKSTART,
            OCI_KICKSTART,
            "field/loopback.cfg",
        ]),
        setup: &[],
        rows: &[(
            "the installer looks for another label",
            &[Swap(INSTALLER, "MiOS-Repo", "MiOS-MismatchedLabel")],
            &["tools/install.sh does not reference [field.repo_partition].label 'MiOS-Repo'"],
        )],
    },
    Fault {
        check: "check_artifact_recipes",
        base: Files(&[SSOT, BIB, ISO, WSL2]),
        setup: &[],
        rows: &[
            (
                "a placeholder password",
                &[Append(
                    BIB,
                    "\n[[customizations.user]]\nname = \"neg\"\npassword = \"$6$REPLACEME_WITH_SHA512_HASH$REPLACEME\"\n",
                )],
                &[
                    "placeholder, which a build would bake into the disk",
                    "bib.toml: customizations.user[0].password is a committed credential",
                ],
            ),
            (
                "a key that is no placeholder",
                &[Append(
                    BIB,
                    "\n[[customizations.user]]\nname = \"neg\"\nkey = \"ssh-ed25519 negativetestbody neg@test\"\n",
                )],
                &["bib.toml: customizations.user[0].key is a committed credential"],
            ),
        ],
    },
    Fault {
        check: "check_build_artifacts_output_dir",
        base: Files(&[SSOT, JUSTFILE]),
        setup: &[],
        rows: &[(
            "a recipe writes to output/",
            &[Append(
                JUSTFILE,
                "\nfake-non-ssot-recipe:\n    mkdir -p output/stray\n",
            )],
            &["Justfile contains non-SSOT output path references"],
        )],
    },
    Fault {
        check: "check_win11_vm_template_xml",
        base: Files(&[SSOT, WIN11]),
        setup: &[],
        rows: &[(
            "a template that is not well-formed",
            &[Append(WIN11, "<invalid_xml>unclosed tag\n")],
            &["win11-secureboot-template.xml is not well-formed XML"],
        )],
    },
    Fault {
        check: "check_v2v_import_ssot",
        base: Files(&[SSOT, V2V]),
        setup: &[],
        rows: &[
            (
                "a format that is not the SSOT's",
                &[Swap(V2V, "\"-of\", output_format,", "\"-of\", \"broken_format\",")],
                &[
                    "does not contain expected '-of qcow2' from SSOT",
                    "ignores [virt.v2v].output_format",
                ],
            ),
            (
                "a fixed format that equals the SSOT's today",
                &[Swap(V2V, "\"-of\", output_format,", "\"-of\", \"qcow2\",")],
                &["ignores [virt.v2v].output_format"],
            ),
        ],
    },
    Fault {
        check: "check_deploy_formats",
        base: Files(&[SSOT, JUSTFILE, BIB, ISO, WSL2]),
        setup: &[],
        rows: &[(
            "a format whose build target does not exist",
            &[Swap(SSOT, "target  = \"wsl2\"", "target  = \"no-such-target\"")],
            &["[deploy.formats.wsl2] names target 'no-such-target', which the Justfile does not define"],
        )],
    },
    Fault {
        check: "check_sbom_metadata",
        base: Files(&["usr/share/mios/artifacts/sbom/bound-images.tsv"]),
        setup: &[],
        rows: &[
            (
                "a model without all its fields",
                &[Write(
                    SBOM_MODELS,
                    "name\tversion\tsha256\turl\nmodel1\t1.0\tdeadbeef\thttps://example.com\n",
                )],
                &["models.tsv:2: empty or missing metadata fields"],
            ),
            (
                "a model whose hash is no SHA256",
                &[Write(SBOM_MODELS, "model1\ta\tb\tc\tdeadbeef\n")],
                &["models.tsv:1: invalid SHA256"],
            ),
        ],
    },
    Fault {
        check: "check_install_uninstall_symmetry",
        base: Files(&[
            SSOT,
            UNINSTALLER,
            "Get-MiOS.ps1",
            "installation/mios-install.ps1",
        ]),
        setup: &[],
        rows: &[(
            "no scheduled task is removed",
            &[Swap(UNINSTALLER, "Unregister-ScheduledTask", "Get-ScheduledTask")],
            &["Uninstall-MiOS.ps1 has no task name removal step (none of Unregister-ScheduledTask)"],
        )],
    },
    Fault {
        check: "check_wsl_distro_resolution",
        base: Files(&["usr/share/mios/windows/mios-claude-mcp-setup.ps1"]),
        setup: &[],
        rows: &[(
            "a fixed distro name",
            &[Write(
                "usr/share/mios/windows/mios-planted-distro.ps1",
                "wsl.exe -d podman-MiOS-DEV -- true\n",
            )],
            &["Script mios-planted-distro.ps1 carries a hardcoded 'podman-MiOS-DEV' distro literal"],
        )],
    },
    Fault {
        check: "check_windows_exe_provenance",
        base: Files(&[
            SSOT,
            "usr/share/mios/windows/MiosServiceTool.cs",
            "usr/share/mios/windows/MiosServiceTool.exe",
        ]),
        setup: &[],
        rows: &[(
            "a program without its source",
            &[Write(
                "usr/share/mios/windows/negative-probe-tool.exe",
                "MZ-not-a-real-binary\n",
            )],
            &["Tracked Windows binary negative-probe-tool.exe lacks reproducible source build"],
        )],
    },
    Fault {
        check: "check_ai_artifacts",
        base: Files(&[SFT, "var/lib/mios/training/dpo.jsonl"]),
        setup: &[],
        rows: &[(
            "a preference record in the chat dataset",
            &[Append(
                SFT,
                "{\"input\":{\"messages\":[]},\"preferred_output\":[],\"non_preferred_output\":[]}\n",
            )],
            &["sft.jsonl:", "missing or invalid 'messages' array"],
        )],
    },
];

pub const CASES: &[Case] = &[(
    "check_bootstrap_sync: a mirrored file or setting that differs, and no bootstrap checkout",
    bootstrap_sync,
)];

/// A folder of the tree stands in for the bootstrap checkout and holds what the shipped manifest mirrors.
fn bootstrap_sync() -> Check {
    const MIRRORED: &str = "bootstrap/installation/UNIFY.md";
    const SETTINGS: &str = "bootstrap/mios.toml";
    let mirrored = setting(&["bootstrap", "sync", "mirror_files"]).as_array();
    let mirrored = mirrored.into_iter().flatten().filter_map(|p| p.as_str());
    let paths: &[&str] = mirrored.chain([SSOT]).collect::<Vec<_>>().leak();
    let env = [Env("MIOS_BOOTSTRAP_ROOT", "<root>/bootstrap")];
    let tree = Tree::new(&Files(paths), &[&env])?;
    let refused = |says: &[&str]| -> Check {
        let done = tree.gate("check_bootstrap_sync")?;
        match done.code {
            0 => Err(format!("was accepted, expected: {says:?}").into()),
            _ => has(&done.out, says).map_err(|e| format!("{e}\n{}", done.out).into()),
        }
    };
    refused(&["bootstrap repo absent", "Law 15 NOT checked"])?;

    for path in paths.iter().filter(|path| **path != SSOT) {
        copy(
            &tree.root().join(path),
            &tree.root().join("bootstrap").join(path),
        )?;
    }
    tree.put(SETTINGS, text(SSOT))?;
    tree.git(&["add", "-A", "-f"])?;
    let clean = tree.gate("check_bootstrap_sync")?;
    assert_eq!(clean.code, 0, "red on equal copies: {}", clean.out);

    let same = tree.text(MIRRORED);
    tree.put(MIRRORED, &format!("{same}\nDRIFT PROBE\n"))?;
    refused(&["1 surface(s) drifted from mios.git: <root>/bootstrap/installation/UNIFY.md"])?;
    tree.put(MIRRORED, &same)?;

    let shipped = format!("= {}", setting(&["colors", "bg"]));
    assert!(text(SSOT).contains(&shipped), "nothing to change");
    tree.put(SETTINGS, &text(SSOT).replace(&shipped, "= \"#010203\""))?;
    refused(&[
        "1 surface(s) drifted from mios.git: <root>/bootstrap/mios.toml",
        "mios.toml: colors.bg",
    ])
}
