// AI-hint: Planted faults for the checks of the drift gate on build and images.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const SBOM: &str = "usr/share/mios/artifacts/sbom/bound-images.tsv";
const POLICY: &str = "usr/lib/containers/policy.json";
const CI: &str = ".github/workflows/mios-ci.yml";
const SYS_BUILD: &str = "usr/libexec/mios/57-mios-sys-build.sh";
const CAPS_DOC: &str = "usr/share/doc/mios/reference/nested-podman-caps.md";
const RENDER: &str = "automation/34-render-quadlets.sh";
const QUICKSHELL: &str = "automation/66-bake-quickshell.sh";
const RECHUNK: &str = "automation/build/rechunk.sh";

/// A sound bake plan: one image of each kind, each in the list it belongs to.
const PLAN: &[Do] = &[
    Write(
        SSOT,
        r#"[build.bake]
core = ["example.org/pulled:1", "example.org/deferred:1", "localhost/own:latest"]
groups = ["sys", "extra"]
firstboot_tokens = ["deferred"]
[build.bake.group_members]
sys = ["own"]
extra = []
"#,
    ),
    Write(PULLED, "[Container]\nImage=example.org/pulled:1\n"),
    Write(
        "usr/share/containers/systemd/deferred.container",
        "[Container]\nImage=example.org/deferred:1\n",
    ),
    Write(SYS_LIST, "localhost/own:latest\n"),
    Write(EXTRA_LIST, "example.org/pulled:1\n"),
    Write(
        "usr/lib/mios/bake/plan.d/firstboot.list",
        "example.org/deferred:1\n",
    ),
];
const PULLED: &str = "usr/share/containers/systemd/pulled.container";
const SYS_LIST: &str = "usr/lib/mios/bake/plan.d/01-sys.list";
const EXTRA_LIST: &str = "usr/lib/mios/bake/plan.d/02-extra.list";

const PROBE: &str = "usr/share/containers/systemd/negprobe.container";
const BOUND: &str = "usr/lib/bootc/bound-images.d/negprobe.container";

const LAW_4: &str = "Containerfile: final instruction must be RUN bootc container lint";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_bake_budget",
        base: Files(&[SSOT, SBOM]),
        setup: &[],
        rows: &[(
            "an image that does not fit on the runner",
            &[Append(
                SBOM,
                "localhost/fake-oversize-layer:latest\tlocal\tsys\t10.0\n",
            )],
            &["check_bake_budget: Day-0 size ", "exceeds SSOT budget"],
        )],
    },
    Fault {
        check: "check_bake_plan",
        base: Files(&[]),
        setup: PLAN,
        rows: &[
            (
                "a firstboot token that fits no image",
                &[Swap(SSOT, "[\"deferred\"]", "[\"bogus_token\", \"deferred\"]")],
                &["Firstboot token 'bogus_token' matches no image in core bake list"],
            ),
            (
                "an image whose tag resolves nowhere",
                &[Swap(PULLED, "pulled:1", "pulled:${UNRESOLVABLE_PROBE_TAG}")],
                &["Quadlet 'pulled' floats its image tag on ${UNRESOLVABLE_PROBE_TAG}"],
            ),
            (
                "a core image that no Quadlet runs",
                &[Swap(SSOT, "core = [", "core = [\"example.org/idle:1\", ")],
                &["Core image 'example.org/idle:1' is not referenced by any Quadlet"],
            ),
            (
                "a list with an image that mios.toml lacks",
                &[Append(EXTRA_LIST, "example.org/bogus:1\n")],
                &[
                    "mismatch in 02-extra.list: missing [], extra [\"example.org/bogus:1\"]",
                    "bake-plan lists are STALE vs mios.toml",
                ],
            ),
            (
                "a list without an image that mios.toml has",
                &[Write(SYS_LIST, "")],
                &["mismatch in 01-sys.list: missing [\"localhost/own:latest\"], extra []"],
            ),
        ],
    },
    Fault {
        check: "check_bake_plan_integrity",
        base: Files(&[]),
        setup: PLAN,
        rows: &[(
            "a firstboot image in a baked list",
            &[Append(EXTRA_LIST, "example.org/deferred:1\n")],
            &["Firstboot token 'deferred' image 'example.org/deferred:1' found in baked group list 02-extra.list"],
        )],
    },
    Fault {
        check: "check_bake_ref_defaults",
        base: Files(&[SSOT, RENDER, QUICKSHELL]),
        setup: &[],
        rows: &[
            (
                "an empty default",
                &[Append(RENDER, ": \"${MIOS_BUILD_BAKE_REFS_ZZZ:-}\"\n")],
                &["automation/34-render-quadlets.sh:: \"${MIOS_BUILD_BAKE_REFS_ZZZ:-}\""],
            ),
            (
                "a default that differs from mios.toml",
                &[Swap(
                    QUICKSHELL,
                    "MIOS_BUILD_BAKE_REFS_QUICKSHELL:-",
                    "MIOS_BUILD_BAKE_REFS_QUICKSHELL:-planted-",
                )],
                &["automation/66-bake-quickshell.sh: MIOS_BUILD_BAKE_REFS_QUICKSHELL default 'planted-"],
            ),
        ],
    },
    Fault {
        check: "check_bound_image_store",
        base: Files(&[]),
        setup: &[
            Write(
                SSOT,
                "[build.bake]\nadditional_image_store = \"/usr/lib/bootc/storage\"\nfirstboot_tokens = []\n",
            ),
            Write(
                PROBE,
                "[Container]\nImage=example/negprobe\nGlobalArgs=--storage-opt=additionalimagestore=/usr/lib/bootc/storage\n",
            ),
            Link(BOUND, "/usr/share/containers/systemd/negprobe.container"),
        ],
        rows: &[
            (
                "a bound Quadlet without the image store",
                &[Write(PROBE, "[Container]\nImage=example/negprobe\n")],
                &["negprobe.container: expected one additionalimagestore=/usr/lib/bootc/storage argument"],
            ),
            (
                "a Quadlet that is bound under another name only",
                &[
                    Gone(BOUND),
                    Write("usr/lib/bootc/bound-images.d/.gitkeep", ""),
                    Link(
                        "usr/lib/bootc/bound-images.d/negprobe-other.container",
                        "/usr/share/containers/systemd/negprobe.container",
                    ),
                ],
                &["bound-images.d/negprobe.container: missing bound Quadlet symlink"],
            ),
            (
                "the store switched on for every container",
                &[Write(
                    "etc/containers/storage.conf",
                    "[storage.options]\nadditionalimagestores = [\"/usr/lib/bootc/storage\"]\n",
                )],
                &["etc/containers/storage.conf: bootc store must not be enabled globally"],
            ),
        ],
    },
    Fault {
        check: "check_containerfile_pinned_clones",
        base: Files(&[
            "Containerfile",
            "usr/share/mios/base/Containerfile",
            "usr/share/mios/cuda/Containerfile",
            "usr/share/mios/node/Containerfile",
            "usr/share/mios/sys/Containerfile",
        ]),
        setup: &[],
        rows: &[(
            "a clone of whatever is newest",
            &[Write(
                "usr/share/mios/sys/Containerfile.testtemp",
                "FROM alpine\nRUN git clone https://github.com/example/unpinned-repo.git /tmp/unpinned\n",
            )],
            &["usr/share/mios/sys/Containerfile.testtemp:2: git clone lacks a selected ref: RUN git clone https://github.com/example/unpinned-repo.git"],
        )],
    },
    Fault {
        check: "check_lint_is_final",
        base: Files(&[]),
        setup: &[Write(
            "Containerfile",
            "FROM x\nLABEL containers.bootc=\"1\"\nRUN bootc container lint --fatal-warnings\n",
        )],
        rows: &[
            (
                "no lint at the end",
                &[Swap("Containerfile", "RUN bootc container lint --fatal-warnings\n", "")],
                &[LAW_4],
            ),
            (
                "the lint without its flag is enough for Law 4",
                &[Swap("Containerfile", " --fatal-warnings", "")],
                &[],
            ),
            (
                "the lint with any other flag",
                &[Swap("Containerfile", "--fatal-warnings", "--skip var-log")],
                &[LAW_4],
            ),
            (
                "an instruction after the lint",
                &[Append("Containerfile", "RUN rm -rf /x\n")],
                &[LAW_4],
            ),
        ],
    },
    Fault {
        check: "check_nested_podman_caps",
        base: Files(&[CI, SYS_BUILD, CAPS_DOC]),
        setup: &[],
        rows: &[
            (
                "a CI build without the fuse device",
                &[Swap(CI, "--device /dev/fuse", "")],
                &[".github/workflows/mios-ci.yml is missing required nested podman flags"],
            ),
            (
                "a system image build that does not retry",
                &[Swap(SYS_BUILD, "build_image_with_retry", "build_image_direct")],
                &["usr/libexec/mios/57-mios-sys-build.sh is missing build_image_with_retry"],
            ),
            (
                "no reference page",
                &[Gone(CAPS_DOC)],
                &["missing reference doc: usr/share/doc/mios/reference/nested-podman-caps.md"],
            ),
        ],
    },
    Fault {
        check: "check_profile_integrity",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[
            (
                "a phase that is not registered",
                &[Swap(
                    SSOT,
                    "\"cleanup\", \"ssot-lint\"",
                    "\"cleanup\", \"planted-phase\", \"ssot-lint\"",
                )],
                &["planted-phase"],
            ),
            (
                "a parent profile that does not exist",
                &[Swap(
                    SSOT,
                    "extends = [\"core\"]",
                    "extends = [\"core\", \"planted-profile\"]",
                )],
                &["planted-profile"],
            ),
            (
                "a second floor",
                &[Swap(SSOT, "extends = [\"core\"]", "extends = [\"core\"]\nfloor   = true")],
                &["more than one profile declares floor"],
            ),
            (
                "a profile without the floor in it",
                &[Swap(
                    SSOT,
                    "[profiles.full]",
                    "[profiles.planted-partial]\npackage_sections = [\"devcontainer\"]\n\n[profiles.full]",
                )],
                &["profile \"planted-partial\" does not contain the floor"],
            ),
            (
                "a floor package that the full image never installs",
                &[
                    Swap(
                        SSOT,
                        "[profiles.core]\n",
                        "[packages.planted-section]\nenable = false\npkgs = [\"planted-pkg\"]\n\n[profiles.core]\n",
                    ),
                    Swap(
                        SSOT,
                        "\"dev_vm_essentials\", \"devcontainer\", \"repos\",",
                        "\"planted-section\", \"dev_vm_essentials\", \"devcontainer\", \"repos\",",
                    ),
                ],
                &["profile \"full\" image never installs: planted-pkg (section planted-section, enable = false)"],
            ),
        ],
    },
    Fault {
        check: "check_rechunk_budget",
        base: Files(&[RECHUNK]),
        setup: &[],
        rows: &[(
            "a layer limit that is not the one of mios.toml",
            &[Swap(RECHUNK, "rechunk_max_layers", "unused_key")],
            &["rechunk.sh does not reference SSOT key rechunk_max_layers"],
        )],
    },
    Fault {
        check: "check_signature_policy",
        base: Files(&[
            SSOT,
            POLICY,
            "usr/share/pki/containers/mios-cosign.pub",
            "usr/share/pki/containers/mios-cosign-backup.pub",
        ]),
        setup: &[],
        rows: &[
            (
                "a policy edited by hand",
                &[Write(
                    POLICY,
                    "{\n  \"default\": [\n    {\n      \"type\": \"reject\"\n    }\n  ]\n}\n",
                )],
                &[STALE_POLICY],
            ),
            (
                "a policy written in other bytes",
                &[Swap(POLICY, "\n  ", "\n   ")],
                &[STALE_POLICY],
            ),
            (
                "a policy that containers/image cannot load",
                &[Write(
                    POLICY,
                    "{\"default\":[{\"type\":\"insecureAcceptEverything\"}]}\n",
                )],
                &[STALE_POLICY],
            ),
            (
                "a mode changed in mios.toml only",
                &[Swap(
                    SSOT,
                    "\npolicy_mode = \"insecureAcceptAnything\"",
                    "\npolicy_mode = \"reject\"",
                )],
                &[STALE_POLICY],
            ),
            (
                "no policy at all",
                &[Lost(POLICY)],
                &["usr/lib/containers/policy.json is tracked but missing"],
            ),
        ],
    },
    Fault {
        check: "check_verify_images",
        base: Files(&[SSOT, "Justfile"]),
        setup: &[],
        rows: &[(
            "a verify-images recipe that checks nothing",
            &[Swap(
                "Justfile",
                "@./tools/lib/native.sh mios-gate verify-images.py",
                "@true",
            )],
            &["the verify-images recipe no longer runs mios-gate verify-images.py"],
        )],
    },
];
const STALE_POLICY: &str =
    "usr/lib/containers/policy.json is not what [security.sigstore] projects";

pub const CASES: &[Case] = &[(
    "mios-gen pod-quadlets: an image store that a Quadlet must not have",
    pod_store,
)];

/// The generator gives a bound Quadlet the image store once, and refuses settings that contradict it.
fn pod_store() -> Check {
    const ARGS: &str = "[\"--log-level=debug\"]";
    const STORE: &str = "--storage-opt=additionalimagestore=/usr/lib/bootc/storage";
    const SOUND: &[Do] = &[Write(
        SSOT,
        r#"[build.bake]
additional_image_store = "/usr/lib/bootc/storage"
firstboot_tokens = ["floating"]
[containers.zz-planted.Container]
Image = "example/core"
User = "825"
Group = "825"
GlobalArgs = ["--log-level=debug"]
"#,
    )];
    let render = |tree: &Tree| {
        let at = |path: &str| tree.root().join(path);
        run(programs().join("mios-gen"))
            .args(["pod-quadlets", "--root"])
            .args([tree.root()])
            .env("MIOS_VENDOR_TOML", at(SSOT))
            .env("MIOS_VENDOR_TOML_D", at("none"))
            .env("MIOS_HOST_TOML", at("none"))
            .env("MIOS_HOST_TOML_D", at("none"))
            .env("MIOS_USER_TOML", at("none"))
            .env("MIOS_USER_TOML_D", at("none"))
            .env("MIOS_POD_OUT", at("units"))
    };
    let tree = Tree::new(&Files(&[]), &[SOUND])?;
    render(&tree).ok()?;
    let unit = tree.text("units/zz-planted.container");
    has(&unit, &["--log-level=debug", STORE])?;
    render(&tree).ok()?;
    assert_eq!(
        unit,
        tree.text("units/zz-planted.container"),
        "a second run changes nothing"
    );

    let refused: &[(&[Do], &str)] = &[
        (
            &[Swap(
                SSOT,
                ARGS,
                "[\"--storage-opt=additionalimagestore=/other\"]",
            )],
            "zz-planted: conflicting bootc additional image store [\"/other\"]",
        ),
        (
            &[Swap(
                SSOT,
                ARGS,
                "[\"--storage-opt=additionalimagestore=/usr/lib/bootc/storage\", \"--storage-opt=additionalimagestore=/usr/lib/bootc/storage\"]",
            )],
            "zz-planted: conflicting bootc additional image store [\"/usr/lib/bootc/storage\", ",
        ),
        (
            &[Swap(SSOT, ARGS, "false")],
            "zz-planted: GlobalArgs must be a string or string array",
        ),
        (
            &[
                Swap(SSOT, "example/core", "example/floating"),
                Swap(
                    SSOT,
                    "--log-level=debug",
                    "--storage-opt=additionalimagestore=/usr/lib/bootc/storage",
                ),
            ],
            "zz-planted: firstboot image cannot use bootc additional image store",
        ),
        (
            &[Swap(SSOT, "\"/usr/lib/bootc/storage\"", "false")],
            "[build.bake].additional_image_store must be an absolute path",
        ),
        (
            &[Swap(SSOT, "[\"floating\"]", "false")],
            "[build.bake].firstboot_tokens must be a string array",
        ),
    ];
    for (changes, why) in refused {
        render(&Tree::new(&Files(&[]), &[SOUND, changes])?).refused(why)?;
    }
    Ok(())
}
