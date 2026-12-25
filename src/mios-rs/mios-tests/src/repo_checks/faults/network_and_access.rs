// AI-hint: Planted faults for the checks of the drift gate on network and access.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const HYPRLAND: &str = "usr/share/mios/hyprland/hyprland.conf";
const ALACRITTY: &str = "etc/skel/.config/alacritty/alacritty.toml";
const LOGO: &str = "usr/share/mios/branding/mios-oem-logo.bmp";
const LOGO_FACTS: &str = "usr/share/mios/branding/mios-oem-logo.bmp.json";
const GUACAMOLE: &str = "usr/share/applications/mios-svc-guacamole.desktop";
const PORTAL: &str = "usr/share/mios/portal/home.js";
const SETTINGS_PAGE: &str = "usr/share/mios/configurator/mios.html";
const SUNSHINE: &str = "usr/lib/firewalld/services/mios-sunshine.xml";
const VFIO: &str = "usr/lib/bootc/kargs.d/01-mios-vfio.toml";
const RENDERED_KARGS: &str = "usr/lib/bootc/kargs.d/99-mios-kargs.toml";
const AI_PROBE: &str = "usr/lib/greenboot/check/wanted.d/40-mios-ai-plane.sh";
const CRITICAL: &str =
    "critical_services = [\"agent-pipe\", \"llm-light\", \"pgvector\", \"hermes\"]";
const WORKLOAD: &str = "usr/share/mios/k3s-workloads/open-webui.yaml";
const OPERATOR_ON: Do = Swap(
    SSOT,
    "[k3s.tailscale_operator.services.open-webui]\nenabled   = false",
    "[k3s.tailscale_operator.services.open-webui]\nenabled   = true",
);
const NODE_OFF: Do = Swap(
    SSOT,
    "[tailscale.services.open-webui]\nenabled = true",
    "[tailscale.services.open-webui]\nenabled = false",
);

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_tailnet_publishers",
        base: Files(&[
            SSOT,
            WORKLOAD,
            "usr/share/mios/k3s-manifests",
            "usr/share/mios/k3s/generated/tailscale/README.md",
        ]),
        setup: &[],
        rows: &[
            (
                "a name that per-node serve and the operator both publish",
                &[OPERATOR_ON],
                &["svc:open-webui: more than one publisher"],
            ),
            (
                "a shared name that nobody publishes",
                &[NODE_OFF],
                &["svc:open-webui: no publisher"],
            ),
            (
                "an operator record whose workload is not rendered",
                &[
                    Swap(
                        SSOT,
                        "[k3s.tailscale_operator]\nenabled          = false",
                        "[k3s.tailscale_operator]\nenabled          = true",
                    ),
                    OPERATOR_ON,
                    NODE_OFF,
                    Gone(WORKLOAD),
                ],
                &["svc:open-webui: workload open-webui has no rendered manifest"],
            ),
            (
                "a front-door manifest written by hand",
                &[Write(
                    "usr/share/mios/k3s/generated/tailscale/mios-tailscale-planted.yaml",
                    "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: planted\n",
                )],
                &["mios-tailscale-planted.yaml differs from the vendor tier"],
            ),
        ],
    },
    Fault {
        check: "check_shared_address_ha",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "a shared name without an availability mode",
            &[Swap(SSOT, "\nportal      = \"k3s-replicas\"\n", "\n")],
            &["svc:portal declares no availability mode"],
        )],
    },
    Fault {
        check: "check_edge_status",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a terminal that no longer reaches the edge",
                &[Swap(
                    ALACRITTY,
                    "\npadding = { x = 0, y = 0 }\n",
                    "\npadding = { x = 7, y = 0 }\n",
                )],
                &["edge alacritty DRIFT", "padding.x=7"],
            ),
            (
                "a full entry that still names an owed lane",
                &[Swap(
                    SSOT,
                    "\nalacritty                = { reach = \"full\",",
                    "\nalacritty                = { reach = \"full\", pending = \"owed-lane\",",
                )],
                &["edge alacritty DRIFT pending=owed-lane"],
            ),
        ],
    },
    Fault {
        check: "check_egress_firewall",
        base: Files(&[
            SSOT,
            "usr/share/mios/security/egress.nft",
            "usr/lib/systemd/system/mios-agent-pipe.service",
        ]),
        setup: &[],
        rows: &[(
            "a hand edit in the generated ruleset",
            &[Append("usr/share/mios/security/egress.nft", "\n# planted\n")],
            &["egress.nft is STALE vs mios.toml [security.egress]"],
        )],
    },
    Fault {
        check: "check_portal_product",
        base: Whole,
        setup: &[],
        rows: &[(
            "the Portal's browser table under another name",
            &[Swap(
                SSOT,
                "\n[desktop.portal.gecko]\n",
                "\n[desktop.portal.gecko_probe]\n",
            )],
            &["[desktop.portal.gecko].name is missing"],
        )],
    },
    Fault {
        check: "check_remote_projections",
        base: Files(&[
            SSOT,
            SUNSHINE,
            "usr/lib/firewalld/services/mios-pxe.xml",
            "usr/lib/firewalld/services/mios-steam-remote-play.xml",
        ]),
        setup: &[],
        rows: &[(
            "a hand edit in a streaming firewall service",
            &[Append(SUNSHINE, "<!-- planted -->\n")],
            &[
                "check_remote_projections: stream-firewall:",
                "mios-sunshine.xml is stale",
            ],
        )],
    },
    Fault {
        check: "check_rbac_tiers",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[
            (
                "an agent ceiling that is no permission tier",
                &[Swap(
                    SSOT,
                    "\nmax_permission  = \"\" ",
                    "\nmax_permission  = \"superuser\" ",
                )],
                &["agents._defaults.max_permission \"superuser\" not in"],
            ),
            (
                "a user ceiling that is no permission tier",
                &[Append(
                    SSOT,
                    "\n[users.planted]\nmax_permission = \"superuser\"\n",
                )],
                &["users.planted.max_permission \"superuser\" not in"],
            ),
        ],
    },
    Fault {
        check: "check_keybind_collisions",
        base: Files(&[SSOT, "usr/share/mios/hyprland/hyprland.lua"]),
        setup: &[],
        rows: &[(
            "an action namespace that is not declared",
            &[Swap(
                SSOT,
                "\naction_namespaces = [\"hypr\", ",
                "\naction_namespaces = [",
            )],
            &["must be <namespace>:<verb> with a namespace in action_namespaces"],
        )],
    },
    Fault {
        check: "check_memory_poisoning_scan",
        base: Files(&[
            SSOT,
            "usr/lib/mios/agent-pipe/server.py",
            "usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py",
        ]),
        setup: &[],
        rows: &[(
            "the memory guard switched off",
            &[Swap(
                SSOT,
                "\nmemory_guard_mode = \"log\"",
                "\nmemory_guard_mode = \"off\"",
            )],
            &["memory_guard_mode in SSOT is 'off'"],
        )],
    },
    Fault {
        check: "check_greenboot",
        base: Files(&[
            SSOT,
            AI_PROBE,
            "usr/lib/greenboot/check/required.d/20-podman.sh",
            "usr/lib/systemd/system/mios-agent-pipe.service",
            "usr/lib/systemd/system/hermes-worker.service",
        ]),
        setup: &[],
        rows: &[
            (
                "a critical service that no probe covers",
                &[Swap(
                    SSOT,
                    CRITICAL,
                    "critical_services = [\"agent-pipe\", \"llm-light\", \"pgvector\", \"hermes\", \"mios-planted\"]",
                )],
                &["[greenboot].critical_services names 'mios-planted'"],
            ),
            (
                "no critical service at all",
                &[Swap(SSOT, CRITICAL, "critical_services = []")],
                &["[greenboot].critical_services is empty or absent"],
            ),
            (
                "the critical services without hermes",
                &[Swap(
                    SSOT,
                    CRITICAL,
                    "critical_services = [\"agent-pipe\", \"llm-light\", \"pgvector\"]",
                )],
                &["[greenboot].critical_services must list 'hermes'"],
            ),
            (
                "the probe of the AI plane is gone",
                &[Gone(AI_PROBE)],
                &["missing health-check script for critical service: agent-pipe"],
            ),
        ],
    },
    Fault {
        check: "check_greenboot_enablement",
        base: Files(&["automation/78-greenboot.sh"]),
        setup: &[],
        rows: &[(
            "a build that does not enable the health check",
            &[Swap(
                "automation/78-greenboot.sh",
                "greenboot-healthcheck.service",
                "disabled-healthcheck.service",
            )],
            &["greenboot services enablement commands are missing in automation/78-greenboot.sh"],
        )],
    },
    Fault {
        check: "check_kargs_projection",
        base: Files(&[
            SSOT,
            VFIO,
            "automation/75-kargs-render.sh",
            "usr/lib/mios/log.sh",
        ]),
        setup: &[],
        rows: &[
            (
                "a hand edit in a rendered kargs file",
                &[Append(VFIO, "# planted\n")],
                &["01-mios-vfio.toml: content drift -- run automation/75-kargs-render.sh"],
            ),
            (
                "a kernel argument whose file was never committed",
                &[Swap(
                    SSOT,
                    "\nhugepages      = \"\"",
                    "\nhugepages      = \"16\"",
                )],
                &["99-mios-kargs.toml: the renderer produces it, but it is not committed"],
            ),
            (
                "a committed file that the settings no longer give",
                &[Write(RENDERED_KARGS, "kargs = [\"hugepages=16\"]\n")],
                &["99-mios-kargs.toml: committed, but the renderer removes it"],
            ),
        ],
    },
    Fault {
        check: "check_sync_copies",
        base: Files(&[SSOT, "etc/wsl.conf", "usr/lib/wsl.conf"]),
        setup: &[],
        rows: &[(
            "a hand edit in a file that sync copies",
            &[Append("usr/lib/wsl.conf", "# planted\n")],
            &["usr/lib/wsl.conf is not a copy of etc/wsl.conf"],
        )],
    },
];

/// Like a [`Fault`], on a tree whose generated files are rendered first: the committed ones may be older than mios.toml.
fn after_render(
    check: &str,
    files: &'static [&'static str],
    render: fn(&Tree) -> Check,
    rows: &[Row],
) -> Check {
    let tree = || -> Result<Tree, Box<dyn Error>> {
        let tree = Tree::new(&Files(files), &[])?;
        render(&tree)?;
        Ok(tree)
    };
    let clean = tree()?.gate(check)?;
    if clean.code != 0 {
        return Err(format!("red on a freshly rendered tree:\n{}", clean.out).into());
    }
    for (name, changes, says) in rows {
        let mut tree = tree()?;
        for change in *changes {
            tree.make(change, false)?;
        }
        if let Some(why) = judge(&tree.gate(check)?, &lines(&clean.out), 0, says) {
            return Err(format!("[{name}] {why}").into());
        }
    }
    Ok(())
}

const EDGE_FILES: &[&str] = &[
    SSOT,
    HYPRLAND,
    ALACRITTY,
    LOGO,
    LOGO_FACTS,
    "usr/lib/mios/mios_toml.py",
    "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_edge.py",
    "usr/libexec/mios/desktop/gpu_terminal.py",
    "usr/libexec/mios/ux/wm_config_gen.py",
    "usr/libexec/mios/win/wt_profile_inject.py",
    "usr/libexec/mios/win/xbox/render_spec.py",
    "usr/share/mios/portal/icon-512.png",
    "usr/share/mios/reference/alias-derivation.tsv",
    "usr/share/mios/sway/config",
    "usr/share/mios/theme/fixtures/edge/portal-term.css",
    "usr/share/mios/theme/fixtures/edge/ttyd-page.json",
    "usr/share/mios/tmux/mios-theme.tmux.conf",
    "usr/share/mios/wsl/terminal-profile.json",
];

fn render_edges(tree: &Tree) -> Check {
    let root = tree.root().to_str().ok_or("a path that is not text")?;
    let write = ["--write-fixture", root];
    for run in [
        miosd("wm_config_gen.py").args(write),
        miosd("gpu_terminal.py").args(write),
        native("mios-install")
            .args(["run", "wt_profile_inject.py"])
            .args(write),
        native("mios-install").args(["run", "render_spec.py", "--write-oem-logo"]),
        native("mios-gen").args(["render-tmux-theme"]).args(write),
        run("python3")
            .args(["usr/lib/mios/agent-pipe/mios_pipe/routing/portal_edge.py"])
            .args(write),
    ] {
        run.env("MIOS_NATIVE_BIN_DIR", programs())
            .env("MIOS_ROOT", root)
            .env("MIOS_VENDOR_TOML", tree.root().join(SSOT))
            .ok()?;
    }
    Ok(())
}

const PORTAL_FILES: &[&str] = &[
    SSOT,
    PORTAL,
    SETTINGS_PAGE,
    "usr/lib/mios/ts/portal/app.ts",
    "usr/lib/mios/ts/portal/application-glyphs-generated.ts",
    "usr/lib/mios/ts/portal/bundle.ts",
    "usr/lib/mios/ts/portal/desktops.ts",
    "usr/lib/mios/ts/portal/editor.ts",
    "usr/lib/mios/ts/portal/facts.ts",
    "usr/lib/mios/ts/portal/links.ts",
    "usr/lib/mios/ts/portal/mesh.ts",
    "usr/lib/mios/ts/portal/qr.ts",
    "usr/lib/mios/ts/portal/render.ts",
    "usr/lib/mios/ts/portal/setpage.ts",
    "usr/lib/mios/ts/portal/settings.ts",
    "usr/lib/mios/ts/portal/status.ts",
    "usr/lib/mios/ts/portal/styles.ts",
    "usr/lib/mios/ts/portal/toml.ts",
    "usr/lib/mios/ts/portal/view.ts",
];

fn bundle_portal(tree: &Tree) -> Check {
    run("node")
        .args(["--experimental-strip-types", "--no-warnings"])
        .args(["usr/lib/mios/ts/portal/bundle.ts", "--root"])
        .args([tree.root()])
        .ok()?;
    Ok(())
}

/// The gate's words when the environment, not the tree, is broken.
fn refused_with(check: &str, name: &str, value: &Path, why: &str) -> Check {
    let gate = run("bash").args([GATE, check]).limit(300);
    let gate = gate.env("MIOS_DRIFT_REQUIRE_TOOLS", "1");
    gate.env(name, value).refused(why).map(|_| ())
}

pub const CASES: &[Case] = &[
    (
        "check_edge_generators: a hand edit in a shipped desktop file",
        || {
            after_render(
                "check_edge_generators",
                EDGE_FILES,
                render_edges,
                &[
                    (
                        "a gap between windows",
                        &[Swap(HYPRLAND, "    gaps_out = 0\n", "    gaps_out = 10\n")],
                        &["hyprland.conf", "gaps_out = 10"],
                    ),
                    (
                        "the record of the boot logo",
                        &[Append(LOGO_FACTS, "\n")],
                        &["mios-oem-logo.bmp.json: sha256"],
                    ),
                ],
            )
        },
    ),
    (
        "check_edge_generators: a changed pixel of the boot logo",
        || {
            let tree = Tree::new(&Files(EDGE_FILES), &[])?;
            render_edges(&tree)?;
            let clean = tree.gate("check_edge_generators")?;
            assert_eq!(clean.code, 0, "{}", clean.out);
            let logo = tree.root().join(LOGO);
            let mut pixels = fs::read(&logo)?;
            pixels[200] ^= 1;
            fs::write(&logo, pixels)?;
            let done = tree.gate("check_edge_generators")?;
            let why = "mios-oem-logo.bmp: sha256";
            judge(&done, &lines(&clean.out), 0, &[why]).map_or(Ok(()), |wrong| Err(wrong.into()))
        },
    ),
    ("check_edge_status: its program is not built", || {
        let empty = tempfile::tempdir()?;
        refused_with(
            "check_edge_status",
            "MIOS_NATIVE_BIN_DIR",
            empty.path(),
            "mios-edge-status is not built",
        )
    }),
    (
        "check_guacamole_consistency: a launcher that opens another port",
        || {
            let render = |tree: &Tree| {
                let gen = native("mios-gen").env("MIOS_NATIVE_BIN_DIR", programs());
                let gen = gen.args(["render-desktop", "--root"]);
                gen.args([tree.root()]).ok().map(|_| ())
            };
            const OTHER_PORT: Do = Swap(GUACAMOLE, "localhost:", "localhost:1");
            const DRIFTED: &str = "DRIFT: mios-svc-guacamole.desktop content drifted";
            const STRAY: &str = "usr/share/applications/planted.desktop";
            const UNDECLARED: &str = "planted.desktop ships but no [desktop.launchers.planted]";
            after_render(
                "check_guacamole_consistency",
                &[SSOT],
                render,
                &[
                    ("another port", &[OTHER_PORT], &[DRIFTED]),
                    (
                        "another port beside a launcher nobody declares",
                        &[OTHER_PORT, Write(STRAY, "[Desktop Entry]\n")],
                        &[DRIFTED, UNDECLARED],
                    ),
                ],
            )
        },
    ),
    (
        "check_portal_home_bundle: a hand edit in the bundle or the settings page",
        || {
            if !installed("node") {
                return skip("node is not installed");
            }
            after_render(
                "check_portal_home_bundle",
                PORTAL_FILES,
                bundle_portal,
                &[
                    (
                        "the bundle",
                        &[Append(PORTAL, "// planted\n")],
                        &["usr/share/mios/portal/home.js differs"],
                    ),
                    (
                        "the settings page",
                        &[Append(SETTINGS_PAGE, "<!-- planted -->\n")],
                        &["usr/share/mios/configurator/mios.html differs"],
                    ),
                ],
            )
        },
    ),
    (
        "check_portal_home_bundle: a file that is current is not named",
        || {
            if !installed("node") {
                return skip("node is not installed");
            }
            let tree = Tree::new(&Files(PORTAL_FILES), &[])?;
            bundle_portal(&tree)?;
            tree.put(PORTAL, "")?;
            let said = tree.gate("check_portal_home_bundle")?.out;
            has(&said, &["usr/share/mios/portal/home.js differs"])?;
            lacks(&said, &["matches its sources"])
        },
    ),
    ("check_portal_home_bundle: node is missing", || {
        let bin = tempfile::tempdir()?;
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            for program in fs::read_dir(dir).into_iter().flatten().flatten() {
                if program.file_name() != "node" {
                    symlink(program.path(), bin.path().join(program.file_name())).ok();
                }
            }
        }
        refused_with(
            "check_portal_home_bundle",
            "PATH",
            bin.path(),
            "node missing under MIOS_DRIFT_REQUIRE_TOOLS=1",
        )
    }),
];
