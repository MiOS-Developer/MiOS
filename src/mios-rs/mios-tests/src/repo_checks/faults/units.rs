// AI-hint: Planted faults for the checks of the drift gate on units.
// AI-related: src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, automation/98-drift-checks.sh
use super::*;

const TOML: &str = "usr/share/mios/mios.toml";
const PRESET: &str = "usr/lib/systemd/system-preset/90-mios.preset";
const ATTEST: &str = "usr/lib/systemd/system/mios-attest.service";
const PROBE: &str = "usr/lib/systemd/system/mios-planted.service";
const QUADLET: &str = "usr/share/containers/systemd/mios-planted.container";
const HOST_QUADLET: &str = "etc/containers/systemd/mios-planted.container";
const RADOSGW: &str = "usr/share/containers/systemd/mios-radosgw.container";
const SIBLING: &str = "usr/lib/mios/agent-pipe/mios_planted.py";
const DAEMON: &str = "src/mios-rs/mios-runtime/src/port/mios_daemon.rs";
const INSTALLER: &str = "automation/50-uupd-installer.sh";
const FONTS: &str = "usr/share/fontconfig/conf.avail/30-mios-geist.conf";

/// The checks that read the rendered Quadlets name the one that is missing, and stop there.
const NOT_RENDERED: Row = (
    "a Quadlet that was not rendered",
    &[Gone(RADOSGW)],
    &["generated Quadlet inputs absent: mios-radosgw.container -- render with: mios-gen pod-quadlets --root <root>"],
);

/// Two units that `mios-unit-gen` renders exactly as they are shipped here.
const PROJECTED: &str = "[unit_projection]
max_drift = 0
max_undeclared = 0
max_undeclared_user = 0
drift = []
strict_no_write = []
strict_no_write_user = []
[units.'mios-a.service'.Service]
ExecStart = '/bin/true'
[user_units.'mios-u.service'.Service]
ExecStart = '/bin/true'
";

const UNORDERED: &[&str] = &[
    "mios-planted.container: local image consumer lacks mios-webtools-firstboot.service ordering",
];

pub const FAULTS: &[Fault] = &[
    Fault {
        check: "check_quadlet_privilege",
        base: Files(&[TOML]),
        setup: &[Write(
            "usr/share/containers/systemd/mios-plain.container",
            "[Container]\nImage=quay.io/x:latest\nUser=1000\nGroup=1000\n[Service]\nDelegate=yes\n",
        )],
        rows: &[
            (
                "a container that runs as root",
                &[Write(HOST_QUADLET, "[Container]\nImage=docker.io/library/alpine:latest\nUser=root\n")],
                &["mios-planted.container: User=root runs as root without a roster entry"],
            ),
            (
                "a container that names no user",
                &[Write(HOST_QUADLET, "[Container]\nImage=docker.io/library/alpine:latest\nDelegate=yes\n")],
                &["mios-planted.container: User= runs as root without a roster entry"],
            ),
            (
                "a container of another user without an SELinux label",
                &[Write(HOST_QUADLET, "[Container]\nImage=quay.io/x:latest\nUser=1000\nGroup=1000\nSecurityLabelDisable=true\n[Service]\nDelegate=yes\n")],
                &["mios-planted.container: --privileged or SecurityLabelDisable=true without a roster entry"],
            ),
        ],
    },
    Fault {
        check: "check_no_mkdir_in_var",
        base: Files(&["Containerfile", INSTALLER]),
        setup: &[],
        rows: &[(
            "a build step that makes a folder in /var",
            &[Write("automation/99-planted.sh", "mkdir -p /var/log/planted\n")],
            &["automation/99-planted.sh:", "1:mkdir -p /var/log/planted", "Law 2 NO-MKDIR-IN-VAR"],
        )],
    },
    Fault {
        check: "check_unit_security",
        base: Files(&[ATTEST, PRESET]),
        setup: &[Write(TOML, "[security.privileged_units]\nmax_exposure_score = 10\nroot = ['mios-attest.service']\njustification = { 'mios-attest.service' = 'reads the TPM' }\n")],
        rows: &[
            (
                "the attestation server is wanted by a target",
                &[Append(ATTEST, "\n[Install]\nWantedBy=multi-user.target\n")],
                &["usr/lib/systemd/system/mios-attest.service: mios-attest-server has 'WantedBy=multi-user.target'"],
            ),
            (
                "the attestation server is enabled in the preset",
                &[Append(PRESET, "\nenable mios-attest.service\n")],
                &["usr/lib/systemd/system-preset/90-mios.preset: mios-attest-server enabled in preset"],
            ),
            (
                "a root service on no register",
                &[Write(PROBE, "[Service]\nType=simple\nExecStart=/bin/true\n")],
                &["usr/lib/systemd/system/mios-planted.service: root service absent from [security.privileged_units]"],
            ),
            (
                "a service without sandboxing",
                &[Write(PROBE, "[Service]\nUser=nobody\nType=simple\nExecStart=/bin/true\n")],
                &["usr/lib/systemd/system/mios-planted.service: long-running service lacks basic sandboxing directives"],
            ),
        ],
    },
    Fault {
        check: "check_preset_roster_complete",
        base: Rendered,
        setup: &[],
        rows: &[
            NOT_RENDERED,
            (
                "a unit without an enable or disable line",
                &[Write(PRESET, "")],
                &["Undeclared MiOS unit: mios-node.service has no enable/disable decision"],
            ),
            (
                "a line for a unit nobody ships",
                &[Append(PRESET, "enable mios-planted.service\n")],
                &["Orphan preset line: 'enable mios-planted.service' does not resolve"],
            ),
        ],
    },
    Fault {
        check: "check_unit_dependency_closure",
        base: Rendered,
        setup: &[Write(PROBE, "[Unit]\nAfter=network-online.target\n")],
        rows: &[
            NOT_RENDERED,
            (
                "a unit that waits for one that does not exist",
                &[Append(PROBE, "After=mios-does-not-exist.service\n")],
                &["usr/lib/systemd/system/mios-planted.service: dangling reference After=mios-does-not-exist.service"],
            ),
            (
                "units of other packages and the targets of a shutdown",
                &[Append(PROBE, "After=greetd.service getty-pre.target modprobe@cdc_acm.service\nBefore=shutdown.target reboot.target halt.target poweroff.target kexec.target\n")],
                &[],
            ),
            (
                "names close to registered ones",
                &[Append(PROBE, "After=greetd-missing.service getty-pre-missing.target modprobe@cdc_acm_missing.service\n")],
                &[
                    "dangling reference After=greetd-missing.service",
                    "dangling reference After=getty-pre-missing.target",
                    "dangling reference After=modprobe@cdc_acm_missing.service",
                ],
            ),
        ],
    },
    Fault {
        check: "check_unit_projection",
        base: Files(&[]),
        setup: &[
            Write(TOML, PROJECTED),
            Write("usr/lib/systemd/system/mios-a.service", "[Service]\nExecStart=/bin/true\n"),
            Write("usr/lib/systemd/user/mios-u.service", "[Service]\nExecStart=/bin/true\n"),
        ],
        rows: &[
            (
                "a raised ceiling",
                &[Swap(TOML, "max_drift = 0", "max_drift = 999")],
                &["[unit_projection].drift holds 0 entries but max_drift is still 999"],
            ),
            (
                "a faithful unit on the register",
                &[Swap(TOML, "drift = []", "drift = ['mios-a.service']"), Swap(TOML, "max_drift = 0", "max_drift = 1")],
                &["NO-LONGER  mios-a.service"],
            ),
            (
                "a hand-edited unit",
                &[Append("usr/lib/systemd/system/mios-a.service", "# hand edit\n")],
                &["DRIFTED    mios-a.service"],
            ),
            (
                "a unit that is not declared",
                &[Write(PROBE, "[Service]\nExecStart=/bin/true\n")],
                &["UNDECLARED mios-planted.service", "1 undeclared > [unit_projection].max_undeclared = 0"],
            ),
            (
                "a placeholder systemd cannot expand",
                &[
                    Write(PROBE, "[Service]\nEnvironment=PLANTED=${MIOS_PLANTED_ABSENT:-1}\n"),
                    Append(TOML, "[units.'mios-planted.service'.Service]\nEnvironment = 'PLANTED=${MIOS_PLANTED_ABSENT:-1}'\n"),
                ],
                &["UNEXPANDABLE mios-planted.service:2"],
            ),
            (
                "the same unit with a plain value",
                &[
                    Write(PROBE, "[Service]\nEnvironment=PLANTED=1\n"),
                    Append(TOML, "[units.'mios-planted.service'.Service]\nEnvironment = 'PLANTED=1'\n"),
                ],
                &[],
            ),
            (
                "a strict unit that may write nowhere",
                &[
                    Write(PROBE, "[Service]\nProtectSystem=strict\n"),
                    Append(TOML, "[units.'mios-planted.service'.Service]\nProtectSystem = 'strict'\n"),
                ],
                &["NO-WRITE     mios-planted.service"],
            ),
            (
                "a strict unit with a folder of its own",
                &[
                    Write(PROBE, "[Service]\nProtectSystem=strict\nStateDirectory=mios-planted\n"),
                    Append(TOML, "[units.'mios-planted.service'.Service]\nProtectSystem = 'strict'\nStateDirectory = 'mios-planted'\n"),
                ],
                &[],
            ),
            (
                "a register entry that is no declared unit",
                &[Swap(TOML, "drift = []", "drift = ['mios-planted.service']")],
                &["[unit_projection].drift names 'mios-planted.service', which [units.*] does not declare"],
            ),
            (
                "no register",
                &[Swap(TOML, "[unit_projection]", "[other]")],
                &["[unit_projection] is absent"],
            ),
        ],
    },
    Fault {
        check: "check_privileged_quadlets_minimal",
        base: Files(&[TOML]),
        setup: &[Write(RADOSGW, "[Container]\nImage=example/planted\nUser=0\n")],
        rows: &[
            (
                "no container to read",
                &[Gone(RADOSGW)],
                &["no .container file in usr/share/containers/systemd"],
            ),
            (
                "a privileged container under another user",
                &[Write(QUADLET, "[Container]\nImage=quay.io/x:latest\nUser=1000\nGroup=1000\nPodmanArgs=--privileged\n[Service]\nDelegate=yes\n")],
                &["Quadlet 'mios-planted.container' carries --privileged but is in neither [security.privileged_quadlets].root nor .elevated"],
            ),
            (
                "a root container without its reason",
                &[Swap(TOML, "# Ceph RADOS Gateway -- uid 0 for ceph admin/storage access", "")],
                &["privileged Quadlet 'mios-radosgw.container' lacks required capability justification comment"],
            ),
        ],
    },
    Fault {
        check: "check_container_names",
        base: Files(&[]),
        setup: &[
            Write(TOML, "[containers.mios-planted.Container]\nContainerName = 'mios-planted'\n"),
            Write(QUADLET, "[Container]\nContainerName=mios-planted\n"),
        ],
        rows: &[(
            "a container without a name",
            &[Swap(TOML, "ContainerName = 'mios-planted'\n", "")],
            &["mios-planted: no ContainerName in the SSOT -- Quadlet would name it 'systemd-mios-planted'"],
        )],
    },
    Fault {
        check: "check_os_update_timer_enabled",
        base: Files(&[TOML, INSTALLER]),
        setup: &[],
        rows: &[(
            "no build step enables the update timer",
            &[Gone(INSTALLER)],
            &["automation/50-uupd-installer.sh does not enable uupd.timer or bootc-fetch-apply-updates.timer"],
        )],
    },
    Fault {
        check: "check_daemon_governor",
        base: Files(&[
            TOML,
            DAEMON,
            "usr/libexec/mios/mios-daemon",
            "usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py",
        ]),
        setup: &[],
        rows: &[
            (
                "a task that never asks for the host pressure",
                &[
                    Swap(DAEMON, "const TASKS: [Entry; 11] = [\n", "const TASKS: [Entry; 12] = [\n    (Daemon::planted_loop, |_| Some(0.0)),\n"),
                    Swap(DAEMON, "    fn cron(&self)", "    fn planted_loop(&self) -> Option<Duration> {\n        None\n    }\n\n    fn cron(&self)"),
                ],
                &["autonomous loop without the host-pressure gate: planted_loop"],
            ),
            (
                "a knob that nothing reads",
                &[Swap(TOML, "\n[daemon]\n", "\n[daemon]\nplanted_knob = 1\n")],
                &["never consumed: [daemon].planted_knob"],
            ),
        ],
    },
    Fault {
        check: "check_module_boundary",
        base: Files(&["usr/lib/mios/agent-pipe/mios_a2a.py"]),
        setup: &[],
        rows: &[
            ("an import that is commented out", &[Write(SIBLING, "# from server import app\n")], &[]),
            (
                "a module that takes a name from the server",
                &[Write(SIBLING, "from server import app\n")],
                &["<root>/usr/lib/mios/agent-pipe/mios_planted.py", "imports the server monolith"],
            ),
            (
                "a module that imports the server",
                &[Write(SIBLING, "import server\n")],
                &["<root>/usr/lib/mios/agent-pipe/mios_planted.py", "imports the server monolith"],
            ),
        ],
    },
    Fault {
        check: "check_render_quadlets",
        base: Files(&[TOML]),
        setup: &[Write(QUADLET, "[Container]\nImage=quay.io/ceph/ceph:v21\nPublishPort=${MIOS_PORTS_COCKPIT}:1\n")],
        rows: &[
            (
                "a placeholder nothing resolves",
                &[Swap(QUADLET, "ceph:v21", "ceph:${MIOS_NOT_A_REAL_VAR}")],
                &["mios-planted.container:2 floats on ${MIOS_NOT_A_REAL_VAR}, which resolved to nothing"],
            ),
            (
                "no folder to look in",
                &[Swap(TOML, "dirs = [\n  \"/etc/containers/systemd\",\n  \"/etc/containers/systemd/users\",", "dirs = []\nplanted = [")],
                &["[build.quadlet_render].dirs is empty"],
            ),
        ],
    },
    Fault {
        check: "check_render_extension_coverage",
        base: Files(&[TOML, "usr/lib/systemd/system/mios-cockpit-link.service"]),
        setup: &[Write("usr/lib/systemd/system/mios-planted.socket", "[Socket]\nListenStream=0.0.0.0:${MIOS_PORTS_COCKPIT_LINK}\n")],
        rows: &[
            (
                "sockets are not rendered",
                &[Swap(TOML, "\"conf\", \"service\", \"socket\",\n]", "\"conf\", \"service\",\n]")],
                &["usr/lib/systemd/system/mios-planted.socket carries a ${MIOS_*} placeholder but '.socket' is not on"],
            ),
            (
                "services are not rendered",
                &[Swap(TOML, "\"conf\", \"service\", \"socket\",\n]", "\"conf\", \"socket\",\n]")],
                &["usr/lib/systemd/system/mios-cockpit-link.service carries a ${MIOS_*} placeholder but '.service' is not on"],
            ),
            (
                "nothing is rendered",
                &[Swap(TOML, "extensions = [\n  \"container\", \"network\",", "extensions = []\nplanted = [\n  \"network\",")],
                &["[build.quadlet_render].extensions is absent or empty"],
            ),
        ],
    },
    Fault {
        check: "check_dag_integrity",
        base: Files(&["usr/lib/systemd/system/mios-webtools-firstboot.service"]),
        setup: &[],
        rows: &[
            (
                "a local image started before it is built",
                &[Write(QUADLET, "[Unit]\nDescription=planted\n[Container]\nImage=localhost/planted:latest\n")],
                UNORDERED,
            ),
            (
                "an order that is commented out",
                &[Write(QUADLET, "[Unit]\n# After=mios-webtools-firstboot.service\n[Container]\nImage=localhost/planted:latest\n")],
                UNORDERED,
            ),
            (
                "a local image started after it is built",
                &[Write(QUADLET, "[Unit]\nAfter=network-online.target mios-webtools-firstboot.service\n[Container]\nImage=localhost/planted:latest\n")],
                &[],
            ),
            (
                "two units that wait for each other",
                &[
                    Write(QUADLET, "[Unit]\nAfter=planted-b.service\n[Container]\nImage=quay.io/planted:latest\n"),
                    Write("usr/lib/systemd/system/planted-b.service", "[Unit]\nAfter=mios-planted.service\n"),
                ],
                &["systemd ordering cycle detected: mios-planted.service -> planted-b.service -> mios-planted.service"],
            ),
            (
                "a local image that ships with the OS",
                &[Write(QUADLET, "[Container]\nImage=localhost/planted:latest\nGlobalArgs=--storage-opt=additionalimagestore=/usr/lib/bootc/storage\n")],
                &[],
            ),
            (
                "two units that wait for each other",
                &[
                    Write(PROBE, "[Unit]\nAfter=mios-planted-too.service\n"),
                    Write("usr/lib/systemd/system/mios-planted-too.service", "[Unit]\nAfter=mios-planted.service\n"),
                ],
                &["systemd ordering cycle detected: mios-planted-too.service -> mios-planted.service -> mios-planted-too.service"],
            ),
        ],
    },
    Fault {
        check: "check_usr_over_etc",
        base: Files(&[FONTS]),
        setup: &[],
        rows: &[(
            "a file in /etc that hides the one in /usr",
            &[Write("etc/fontconfig/conf.avail/30-mios-geist.conf", "")],
            &["etc/fontconfig/conf.avail/30-mios-geist.conf shadows usr/share/fontconfig/conf.avail/30-mios-geist.conf"],
        )],
    },
    Fault {
        check: "check_etc_duplicates",
        base: Files(&[]),
        setup: &[Write(QUADLET, "[Container]\n")],
        rows: &[(
            "a container in /etc that hides the generated one",
            &[Write(HOST_QUADLET, "# planted\n")],
            &["<root>/etc/containers/systemd/mios-planted.container (shadows <root>/usr/share/containers/systemd/mios-planted.container)"],
        )],
    },
    Fault {
        check: "check_pod_quadlets",
        base: Rendered,
        setup: &[],
        rows: &[
            NOT_RENDERED,
            (
                "a hand-edited container",
                &[Append(RADOSGW, "\n# planted\n")],
                &["DRIFT <root>/usr/share/containers/systemd/mios-radosgw.container"],
            ),
            (
                "a password with a default in a container",
                &[
                    Append(TOML, "\n[containers.planted.Container]\nImage = \"alpine\"\nUser = \"826\"\nGroup = \"826\"\nEnvironment = [\"POSTGRES_PASSWORD=${MIOS_PGVECTOR_PASS:-mios}\"]\n"),
                    Env("MIOS_PG_PASS", "planted-secret-123"),
                ],
                &["Quadlet 'planted.container' attempts to emit non-placeholder password literal 'POSTGRES_PASSWORD=", "(Law 11)"],
            ),
            (
                "a root container off the roster",
                &[Append(TOML, "\n[containers.planted.Container]\nImage = \"alpine\"\nUser = \"0\"\nGroup = \"826\"\n")],
                &["Container 'planted' attempts User=0 but is not listed in [security.privileged_quadlets].root in mios.toml (Law 6)"],
            ),
            (
                "a rendered container that git neither tracks nor ignores",
                &[
                    Swap(".gitignore", "\n/usr/share/containers/systemd/mios-radosgw.container\n", "\n"),
                    Gone(RADOSGW),
                    Loose(RADOSGW, ""),
                ],
                &["neither tracked nor git-ignored; add each to the rendered Quadlet block of .gitignore: usr/share/containers/systemd/mios-radosgw.container"],
            ),
        ],
    },
];

pub const CASES: &[Case] = &[(
    "check_quadlet_privilege: the generator is given a container without a user",
    || {
        const SETTINGS: &str = "[build.bake]
additional_image_store = '/usr/lib/bootc/storage'
firstboot_tokens = ['floating']
[containers.planted.Container]
Image = 'example/core'
User = '825'
Group = '825'
GlobalArgs = ['--log-level=debug']
";
        const UNIT: &str = "usr/share/containers/systemd/planted.container";
        let tree = Tree::new(&Files(&[]), &[&[Write(TOML, SETTINGS)]])?;
        let render = || {
            native("mios-gen")
                .args(["pod-quadlets", "--root"])
                .args([tree.root()])
        };
        render().ok()?;
        let unit = tree.text(UNIT);
        has(
            &unit,
            &[
                "--log-level=debug",
                "--storage-opt=additionalimagestore=/usr/lib/bootc/storage",
            ],
        )?;
        render().ok()?;
        assert_eq!(tree.text(UNIT), unit, "a second run changed the unit");
        tree.put(TOML, &SETTINGS.replace("User = '825'\nGroup = '825'\n", ""))?;
        render().refused("Container 'planted' declares no User=/Group=")?;
        Ok(())
    },
)];
