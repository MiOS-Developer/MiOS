// AI-hint: Planted faults for the checks of the drift gate on nodes and blades.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const SCHEMA: &str = "usr/share/mios/postgres/schema-init.sql";
const REQUIRES: &str = "\n[blade.requires]\n";
const FENCING: &str = "usr/lib/systemd/system/mios-ha-bootstrap.service";
const HYBRID: &str = "usr/lib/systemd/system/mios-hybrid.target";
const BLADE_LIB: &str = "usr/lib/mios/blade.sh";
const KARG: &str = "usr/lib/bootc/kargs.d/05-mios-blade.toml";
const GPU_DROPIN: &str = "usr/share/mios/dropins/blade-gpu-serving.conf";
const HOSTAPD: &str = "usr/lib/systemd/system/mios-hostapd.service";
const ROLE_DROPIN: &str =
    "usr/lib/systemd/system/mios-hostapd.service.d/50-blade-hardware-role.conf";
const HUMMINGBIRD: &str = "Containerfile.hummingbird";
const COMPARISON: &str = "usr/share/doc/mios/reference/metal-vs-hosted.md";
const VFIO: &str = "usr/libexec/mios/mios-metal-vfio-gen";
const CLEVIS: &str = "usr/libexec/mios/mios-clevis-luks-gen";
const CLEVIS_ENV: &str = "etc/mios/clevis-luks.env";
const CEPHFS_SETUP: &str = "automation/firstboot/mios-cephfs-mount-setup.sh";
const HOME: &str = "usr/share/mios/systemd/home-@.mount.tmpl";
const HOME_AUTO: &str = "usr/share/mios/systemd/home-@.automount.tmpl";

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_k3s_cluster",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[(
            "a machine on a hard disk listed as a server",
            &[
                Swap(
                    SSOT,
                    "machines = []\nagents = []\nmachine_name = \"\"\n",
                    "machines = [\"negblade\", \"b\", \"c\"]\nagents = []\nmachine_name = \"negblade\"\n",
                ),
                Swap(
                    SSOT,
                    "[k3s.cluster]\nrole                    = \"\"\n",
                    "[k3s.cluster]\nrole                    = \"server\"\n",
                ),
                Swap(
                    SSOT,
                    "\n[k3s.cluster.storage]\n",
                    "\n[k3s.cluster.storage]\nnegblade = \"hdd\"\n",
                ),
            ],
            &["negblade (hdd) refused as a server"],
        )],
    },
    Fault {
        check: "check_k3s_workloads",
        base: Whole,
        setup: &[],
        rows: &[(
            "a member taken out of its pod",
            &[Swap(
                SSOT,
                "members     = [\n  \"mios-adguard\",\n",
                "members     = [\n",
            )],
            &["pod mios-system member mios-adguard"],
        )],
    },
    Fault {
        check: "check_fleet_safety",
        base: Files(&[SSOT, FENCING]),
        setup: &[Write(
            "usr/share/containers/systemd/mios-k3s.container",
            "[Container]\nExec=server\n",
        )],
        rows: &[(
            "a live hazard taken off the register",
            &[Swap(SSOT, "  \"pacemaker-unfenced\",\n", "")],
            &["pacemaker-unfenced: fencing is disabled (usr/lib/systemd/system/mios-ha-bootstrap.service:"],
        )],
    },
    Fault {
        check: "check_node_pool",
        base: Files(&[SSOT]),
        setup: &[],
        rows: &[
            (
                "two nodes on one endpoint, model and lane",
                &[Swap(
                    SSOT,
                    "\n[nodes.local-heavy]\n",
                    "\n[nodes.local-planted]\nendpoint = \"http://localhost:${MIOS_PORTS_LLM_HEAVY}/v1\"\nmodel = \"mios-heavy\"\nlane = \"gpu\"\napi = \"llamacpp\"\nhealth_gate = true\n[nodes.local-heavy]\n",
                )],
                &["[nodes].local-planted duplicates [nodes].local-heavy exactly"],
            ),
            (
                "a lane without a budget",
                &[Swap(
                    SSOT,
                    "lane        = \"gpu\"  ",
                    "lane        = \"planted-quantum\"  ",
                )],
                &["[nodes].local-heavy declares lane 'planted-quantum', which [dispatch].lane_priority does not budget"],
            ),
            (
                "a port that no overlay can move",
                &[Swap(
                    SSOT,
                    "\"http://localhost:${MIOS_PORTS_LLM_HEAVY}/v1\"\nmodel       = \"mios-heavy\"",
                    "\"http://localhost:8520/v1\"\nmodel       = \"mios-heavy\"",
                )],
                &["[nodes].local-heavy bakes port 8520 into its endpoint"],
            ),
        ],
    },
    Fault {
        check: "check_role_ssot",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a blade type that no archetype has",
                &[Swap(SSOT, "\n[blade]\ntype = \"hybrid\"\n", "\n[blade]\ntype = \"developer\"\n")],
                &["[blade].type is 'developer', which"],
            ),
            (
                "the retired profile role",
                &[Append(SSOT, "\n[profile]\nrole = \"developer\"\n")],
                &["[profile].role is 'developer', which is not a legal [blade].type"],
            ),
            (
                "a role target that conflicts with nothing",
                &[Swap(HYBRID, "\nConflicts=", "\n#")],
                &["mios-hybrid.target does not conflict with"],
            ),
            (
                "an alias that systemd cannot install",
                &[Append(HYBRID, "\nAlias=default.target.mios-hybrid\n")],
                &["mios-hybrid.target declares Alias=default.target.mios-hybrid -- an alias must carry the same suffix"],
            ),
            (
                "an archetype spelled out in blade code",
                &[Append(BLADE_LIB, "\ncase \"$ROLE\" in endpoint) TARGET=x ;; esac\n")],
                &["spells the archetype 'endpoint' as a literal"],
            ),
            (
                "a capability that no unit requires",
                &[Swap(
                    SSOT,
                    "\nendpoint   = []\n",
                    "\nendpoint   = []\nplanted    = [\"planted-decorative-cap\"]\n",
                )],
                &["capability 'planted-decorative-cap' is granted by an archetype but required by NO unit"],
            ),
        ],
    },
    Fault {
        check: "check_blade_karg",
        base: Files(&[SSOT, KARG]),
        setup: &[],
        rows: &[
            (
                "a hand-edited blade type",
                &[Swap(KARG, "mios.blade=hybrid", "mios.blade=plantedhandedited")],
                &["usr/lib/bootc/kargs.d/05-mios-blade.toml: drifted from SSOT"],
            ),
            (
                "no projection at all",
                &[Gone(KARG)],
                &["usr/lib/bootc/kargs.d/05-mios-blade.toml: cannot read projection"],
            ),
        ],
    },
    Fault {
        check: "check_blade_coverage",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a container that is classified nowhere",
                &[Swap(
                    SSOT,
                    "\nmios-searxng                   = [\"service-plane\"]\n",
                    "\n",
                )],
                &["unit 'mios-searxng' is classified nowhere"],
            ),
            (
                "a capability that no archetype grants",
                &[Swap(
                    SSOT,
                    "\nmios-llm-heavy     = [\"gpu-serving\", \"service-plane\"]",
                    "\nmios-llm-heavy     = [\"mios-planted-uncapability\"]",
                )],
                &["capability 'mios-planted-uncapability' (required by mios-llm-heavy) is granted by NO archetype"],
            ),
            (
                "a seat-side unit that only a gated unit dials",
                &[
                    Swap(
                        SSOT,
                        "\nmios-hermes-browser-worker     = [\"service-plane\", \"agent-browser\"]",
                        "\n",
                    ),
                    Swap(
                        SSOT,
                        "\n  \"mios-hermes-browser\",\n",
                        "\n  \"mios-hermes-browser\",\n  \"mios-hermes-browser-worker\",\n",
                    ),
                ],
                &["seat-side mios-hermes-browser-worker binds '"],
            ),
        ],
    },
    Fault {
        check: "check_blade_reconcile_schema",
        base: Files(&[SSOT, SCHEMA]),
        setup: &[],
        rows: &[(
            "a merge rule for a table without provenance",
            &[Swap(
                SSOT,
                "\nconfig_kv    = \"conflict-is-error\"",
                "\nbogus_class  = \"union-by-hash\"\nconfig_kv    = \"conflict-is-error\"",
            )],
            &["declares no table 'bogus_class'"],
        )],
    },
    Fault {
        check: "check_blade_dropins",
        base: Rendered,
        setup: &[],
        rows: &[
            (
                "a hand edit of a drop-in",
                &[Append(GPU_DROPIN, "# hand-edit\n")],
                &["usr/share/mios/dropins/blade-gpu-serving.conf: drifted from SSOT"],
            ),
            (
                "a capability whose drop-in was never rendered",
                &[Swap(
                    SSOT,
                    REQUIRES,
                    "\n[blade.requires]\nmios-negprobe = [\"negprobe-cap\"]\n",
                )],
                &[
                    "usr/share/mios/dropins/blade-negprobe-cap.conf: cannot read projection",
                    "usr/share/mios/dropins/k3s-node-selectors.yaml: drifted from SSOT",
                ],
            ),
            (
                "a capability that would escape the directory",
                &[Swap(
                    SSOT,
                    REQUIRES,
                    "\n[blade.requires]\nmios-negprobe = [\"../negprobe\"]\n",
                )],
                &["blade.requires.mios-negprobe: unsafe capability \"../negprobe\""],
            ),
        ],
    },
    Fault {
        check: "check_plane_boundary",
        base: Files(&[SSOT, ROLE_DROPIN]),
        // The clean run holds the drop-in to both start conditions.
        setup: &[Write(
            HOSTAPD,
            "[Unit]\nDescription=planted access point\n[Service]\nExecStart=/bin/true\n",
        )],
        rows: &[
            (
                "a hardware unit without its drop-in",
                &[Gone(ROLE_DROPIN)],
                &[
                    "hardware-role unit mios-hostapd (role radio) lacks ConditionPathExists=/etc/mios/node.d/bare-metal",
                    "hardware-role unit mios-hostapd (role radio) lacks ConditionVirtualization=no",
                ],
            ),
            (
                "a hardware unit that a guest could start",
                &[Swap(ROLE_DROPIN, "ConditionVirtualization=no\n", "")],
                &["mios-hostapd (role radio) lacks ConditionVirtualization=no"],
            ),
            (
                "a guest archetype that claims the radio",
                &[Swap(
                    SSOT,
                    "\nheadless   = [\"service-plane\"]\n",
                    "\nheadless   = [\"service-plane\", \"radio\"]\n",
                )],
                &["guest-plane archetype headless claims hardware role radio"],
            ),
            (
                "a WAN gateway that a guest archetype can start",
                &[Swap(
                    SSOT,
                    REQUIRES,
                    "\n[blade.requires]\nmios-wan-gateway = \"service-plane\"\n",
                )],
                &["guest-plane archetype headless claims hardware role wan-gateway"],
            ),
            (
                "another marker than the drop-in waits for",
                &[Swap(
                    SSOT,
                    "\nbare_metal_marker = \"/etc/mios/node.d/bare-metal\"\n",
                    "\nbare_metal_marker = \"/etc/mios/negprobe-marker\"\n",
                )],
                &["mios-hostapd (role radio) lacks ConditionPathExists=/etc/mios/negprobe-marker"],
            ),
            (
                "a bare-metal default node kind",
                &[Swap(SSOT, "\nnode_kind = \"node\"\n", "\nnode_kind = \"blade\"\n")],
                &["hardware role radio (mios-hostapd) is open to the default node kind blade"],
            ),
        ],
    },
    Fault {
        check: "check_hummingbird",
        base: Files(&[SSOT, HUMMINGBIRD]),
        setup: &[],
        rows: &[
            (
                "every stage on another base image",
                &[Swap(
                    HUMMINGBIRD,
                    "FROM localhost/mios-base:latest",
                    "FROM localhost/negprobe-base:latest",
                )],
                &["Containerfile.hummingbird base image does not match distroless_base"],
            ),
            (
                "a shell in the final stage",
                &[Append(HUMMINGBIRD, "RUN [\"/bin/bash\", \"-c\", \"true\"]\n")],
                &["Containerfile.hummingbird final stage contains /bin/bash"],
            ),
            (
                "a final stage that runs as root",
                &[Swap(HUMMINGBIRD, "\nUSER 65534:65534\n", "\nUSER 0\n")],
                &["Containerfile.hummingbird final stage USER is not 65534 or 65534:65534"],
            ),
        ],
    },
    Fault {
        check: "check_metal_vs_hosted",
        base: Whole,
        setup: &[],
        rows: &[
            (
                "a hand-edited comparison",
                &[Swap(COMPARISON, "| Units started | **", "| Units started | **1")],
                &["metal-vs-hosted.md has drifted from the SSOT"],
            ),
            ("no comparison at all", &[Gone(COMPARISON)], &["metal-vs-hosted.md is missing -- run the generator"]),
        ],
    },
    Fault {
        check: "check_metal_vfio",
        base: Files(&[SSOT, VFIO]),
        setup: &[],
        rows: &[(
            "a generator that prints something else",
            &[Program(VFIO, "#!/bin/sh\necho \"METAL_BROKEN=true\"\n")],
            &["disagrees with [metal] SSOT: MIOS_METAL_ENABLED: not emitted at all (expected 'false')"],
        )],
    },
    Fault {
        check: "check_clevis_luks",
        base: Files(&[SSOT, CLEVIS, CLEVIS_ENV]),
        setup: &[],
        rows: &[
            (
                "a generator that prints something else",
                &[Program(CLEVIS, "#!/bin/sh\necho \"CLEVIS_BROKEN=true\"\n")],
                &["generator rc=0: CLEVIS_BROKEN=true", "did not project [security.luks]"],
            ),
            (
                "a setting changed but not projected",
                &[Swap(
                    SSOT,
                    "\nenabled = false\npin     = \"tpm2\"\n",
                    "\nenabled = true\npin     = \"tpm2\"\n",
                )],
                &["+CLEVIS_LUKS_ENABLED=\"true\"", "is out of sync with [security.luks] SSOT"],
            ),
            (
                "no LUKS table in the SSOT",
                &[Swap(SSOT, "\n[security.luks]\n", "\n[security.negprobe]\n")],
                &["generator rc=1: mios-clevis-luks-gen: [security.luks] table missing from <root>/usr/share/mios/mios.toml"],
            ),
        ],
    },
    Fault {
        check: "check_cephfs_ssot",
        base: Files(&[SSOT, HOME, HOME_AUTO, CEPHFS_SETUP]),
        setup: &[],
        rows: &[
            (
                "a template that names a missing key",
                &[Swap(
                    SSOT,
                    "\nmount_options                   = \"noatime,fsc,_netdev\"",
                    "\n",
                )],
                &["no corresponding key 'mount_options'"],
            ),
            (
                "templates without a token the check knows",
                &[
                    Swap(HOME, "{MIOS_STORAGE_CEPHFS_", "{mios_storage_cephfs_"),
                    Swap(HOME_AUTO, "{MIOS_STORAGE_CEPHFS_", "{mios_storage_cephfs_"),
                ],
                &["so nothing was compared"],
            ),
        ],
    },
];
pub const CASES: &[Case] = &[];
