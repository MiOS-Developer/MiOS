#!/usr/bin/env python3
# AI-hint: Asserts the cluster/remote daemons bind the SSOT [ports] value instead of their upstream defaults: k3s API (Quadlet and native unit) on [ports].k3s_api, guacd on [ports].guacd with mios-guacamole pointed at it, matchbox on [ports].pxe_hub_api, guacamole Tomcat on [ports].guacamole_web, mios-guacamole reading the GUACAMOLE_HOME template render-guacamole writes ([guacamole]); image-entrypoint Exec= lines start with a flag so the port options are parsed. Each case is checked against the rendered unit the image ships. Also: every container uses only keys Quadlet knows, K3s starts no second copy of a service, and a WSL guest runs every container it can.
# AI-related: usr/share/mios/mios.toml, usr/lib/systemd/system/k3s.service
# AI-doc: usr/share/doc/mios/manual/tests.md
import os
import re
import shutil
import subprocess
import tempfile
import sys
import tomllib
import xml.etree.ElementTree as ET
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
QUADLETS = ROOT / "usr/share/containers/systemd"
UNITS = ROOT / "usr/lib/systemd/system"


def directive(text: str, key: str) -> list[str]:
    return [m.group(1).strip() for m in re.finditer(rf"^{key}=(.*)$", text, re.M)]


class DeployedK3s(unittest.TestCase):
    """Exercise the split build context and image root without starting any unit."""

    @unittest.skipUnless(sys.platform.startswith("linux") and all(shutil.which(x) for x in
                         ("miosd", "mios-gen", "mios-unit-gen", "mios-render-quadlets", "systemd-analyze"))
                         and Path("/usr/lib/systemd/system-generators/podman-system-generator").is_file(),
                         "requires MiOS-DEV native tools and Quadlet")
    def test_image_argv_and_roles(self):
        self.assertIn("MIOS_QUADLET_DEPLOY_ROOT=/ /tmp/build/automation/build.sh", (ROOT / "Containerfile").read_text())
        with tempfile.TemporaryDirectory(prefix="mios-k3s-bake-") as tmp:
            build, image = Path(tmp, "build"), Path(tmp, "image")
            toml = Path("usr/share/mios/mios.toml")
            for base in (build, image):
                (base / toml).parent.mkdir(parents=True)
                shutil.copy(ROOT / toml, base / toml)
            shutil.copytree(ROOT / "usr/lib/sysusers.d", build / "usr/lib/sysusers.d")
            scripts = build / "automation"
            shutil.copytree(ROOT / "automation/lib", scripts / "lib")
            generate, render, fanout = ("33-generate-quadlets.sh", "34-render-quadlets.sh", "48-mios-dropin-fanout.sh")
            for name in (generate, render, fanout):
                shutil.copy(ROOT / "automation" / name, scripts / name)
            out = image / "usr/share/containers/systemd"
            out.mkdir(parents=True)
            system = image / "usr/lib/systemd/system"
            system.mkdir(parents=True)
            for name in ("mios-node.service", "mios-opencode-gateway.service"):
                shutil.copy(UNITS / name, system / name)
            env = dict(PATH=os.environ["PATH"], HOME=tmp, MIOS_ROOT=str(build),
                       MIOS_QUADLET_DEPLOY_ROOT=str(image), MIOS_VENDOR_TOML=str(build / toml),
                       MIOS_UNIT_REF=str(ROOT / "tools/mios-unit-ref.py"),
                       MIOS_BUILD_BAKE_ADDITIONAL_IMAGE_STORE=tmp,
                       MIOS_BUILD_QUADLET_RENDER_GENERATED_MODE="off",
                       QUADLET_UNIT_DIRS=str(out))

            def run(*cmd, ok=True, extra=None, error=None):
                res = subprocess.run(cmd, env=env | (extra or {}), capture_output=True, text=True, timeout=120)
                self.assertEqual(res.returncode == 0, ok, (cmd, res.stdout[-500:], res.stderr[-800:]))
                if error:
                    self.assertIn(error, res.stderr)
                return res.stdout

            run("mios-unit-gen", "blade-dropins", "--root", build)
            shutil.copytree(build / "usr/share/mios/dropins", image / "usr/share/mios/dropins")
            run("bash", scripts / generate)
            run("bash", scripts / fanout)
            unit = out / "mios-k3s.container"
            template = unit.read_text()
            self.assertIn("${MIOS_PORTS_K3S_API:-", template)
            ports = tomllib.loads((build / toml).read_text())["ports"]
            default = ports["k3s_api"]
            piper = out / "mios-piper.container"
            webui = out / "mios-open-webui.container"
            self.assertIn("${MIOS_PORTS_PIPER", piper.read_text())
            self.assertIn("${MIOS_PORTS_OPEN_WEBUI_APP", webui.read_text())
            for port in (default, 18450):
                unit.write_text(template)
                extra = {} if port == default else {"MIOS_PORTS_K3S_API": str(port)}
                run("bash", scripts / render, extra=extra)
                # PS5 journal showed these exact input templates reached the two apps.
                self.assertIn(f"--port {ports['piper']}", directive(piper.read_text(), "Exec")[0])
                self.assertNotIn("${MIOS_PORTS_PIPER", piper.read_text())
                self.assertIn(f"PORT={ports['open_webui_app']}", webui.read_text())
                self.assertNotIn("${MIOS_PORTS_OPEN_WEBUI_APP", webui.read_text())
                node = (system / "mios-node.service").read_text()
                gateway = (system / "mios-opencode-gateway.service").read_text()
                self.assertIn(f"MIOS_PORTS_NODE={ports['node']}", node)
                self.assertIn(f"MIOS_AI_ENDPOINT=http://127.0.0.1:{ports['agent_pipe']}/v1", node)
                self.assertIn(f"MIOS_PORTS_OPENCODE_GATEWAY={ports['opencode_gateway']}", gateway)
                self.assertIn("MIOS_OPENCODE_HOST=127.0.0.1", gateway)
                self.assertNotIn("${MIOS_PORTS", node + gateway)
                dest = image / str(port)
                dest.mkdir()
                run("/usr/lib/systemd/system-generators/podman-system-generator", "-no-kmsg-log", dest)
                service = (dest / "mios-k3s.service").read_text()
                argv = directive(service, "ExecStart")[0].split()
                self.assertEqual([x for x in argv if x.startswith("--https-listen-port")],
                                 [f"--https-listen-port={port}"])
            for invalid in ("0", "65536", "${UNRESOLVED}", "not-a-number"):
                unit.write_text(template)
                run("bash", scripts / render, extra={"MIOS_PORTS_K3S_API": invalid}, ok=False)

            # A renderer reporting success is not proof the final profile is usable.
            unit.write_text(template)
            run("bash", scripts / render)
            for path, port, unrendered in (
                (piper, f"--port {ports['piper']}", "--port ${MIOS_PORTS_PIPER:-8179}"),
                (webui, f"PORT={ports['open_webui_app']}", "PORT=${MIOS_PORTS_OPEN_WEBUI_APP:-8230}"),
            ):
                good = path.read_text()
                self.assertIn(port, good)
                path.write_text(good.replace(port, unrendered))
                run("bash", scripts / render, ok=False, error=f"{path}: final Quadlet",
                    extra={"MIOS_RENDER_QUADLETS_BIN": shutil.which("true")})
                path.write_text(good)

            # Use the actual fan-out and generated marker conditions in an isolated namespace.
            marker = "/etc/rancher/k3s/mios-agent-role"
            caps = "/etc/mios/blade.d/"
            for name, text, required in (
                ("mios-k3s", service, {caps + "controller", caps + "service-plane", "!" + marker}),
                ("k3s", (UNITS / "k3s.service").read_text(), {caps + "service-plane", "!" + marker}),
                ("k3s-agent", (UNITS / "k3s-agent.service").read_text(), {caps + "service-plane", marker}),
            ):
                paths = directive(text, "ConditionPathExists")
                for drop in (system / (name + ".service.d")).glob("50-blade-*.conf"):
                    paths += directive(drop.read_text(), "ConditionPathExists")
                self.assertEqual(set(paths), required)
                for role, files in (("seat", []), ("agent", [caps + "service-plane", marker]),
                                    ("server", [caps + "service-plane", caps + "controller"]),
                                    ("hybrid-agent", [caps + "service-plane", caps + "controller", marker])):
                    base = image / role
                    for path in files:
                        target = base / path.lstrip("/")
                        target.parent.mkdir(parents=True, exist_ok=True)
                        target.touch()
                    conditions = ["ConditionPathExists=" + p.replace("/etc/", str(base) + "/etc/") for p in paths]
                    allowed = role == "server" if name != "k3s-agent" else role in ("agent", "hybrid-agent")
                    run("systemd-analyze", "condition", *conditions, ok=allowed)


class BladePortWiring(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
            ssot = tomllib.load(f)
        cls.ports = ssot["ports"]
        cls.guacamole = ssot["guacamole"]
        cls.containers = ssot["containers"]
        cls.units = ssot["units"]

    def ref(self, key: str) -> str:
        """The port as a generated Quadlet writes it (Law 7, db0d35b20): a reference the
        bake expands from the layered SSOT, its default the vendor [ports] value."""
        return f"${{MIOS_PORTS_{key.upper()}:-{self.ports[key]}}}"

    def quadlet_exec(self, name: str) -> str:
        execs = directive((QUADLETS / name).read_text(encoding="utf-8"), "Exec")
        self.assertEqual(len(execs), 1, f"{name}: expected one Exec=")
        return execs[0]

    def test_k3s_quadlet_listens_on_ssot_port(self):
        argv = self.quadlet_exec("mios-k3s.container").split()
        self.assertEqual(argv[0], "server")     # the image starts k3s itself
        self.assertIn(f"--https-listen-port={self.ref('k3s_api')}", argv)

    def test_the_trace_viewer_sends_its_own_traces_to_its_own_receiver(self):
        # Its default, 4317, has no listener here: it then logged a failed connection every few seconds.
        environment = dict(e.split("=", 1) for e in self.containers["mios-otelcol"]["Container"]["Environment"])
        port = environment["COLLECTOR_OTLP_GRPC_HOST_PORT"]
        self.assertEqual(environment.get("OTEL_EXPORTER_OTLP_ENDPOINT"), f"http://localhost{port}")

    def test_k3s_does_not_start_second_copies_of_the_services(self):
        # K3s deploys every .yaml, .yml and .json file in server/manifests at start.
        volumes = self.containers["mios-k3s"]["Container"]["Volume"]
        volumes = [volumes] if isinstance(volumes, str) else volumes
        self.assertIn("/var/lib/rancher/k3s:/var/lib/rancher/k3s:Z", volumes)
        self.assertEqual([v for v in volumes if "server/manifests" in v], [])
        # An older K3s file in /etc still mounts this folder there.
        manifests = ROOT / "usr/share/mios/k3s-manifests"
        shipped = {p.relative_to(manifests).as_posix() for p in manifests.rglob("*")
                   if p.is_file() or p.is_symlink()}
        self.assertEqual(shipped, {"README.md", "generated/tailscale/README.md"})
        native = self.units["k3s.service"]["Unit"]
        self.assertIn("mios-k3s.service", native["After"].split())  # one stops before the other starts
        role = self.units["mios-k3s-master.target"]["Unit"]
        self.assertEqual((role["Requires"], role["Wants"]), ("multi-user.target", "mios-k3s.service"))

    def test_one_k3s_per_host_without_conflicts(self):
        """A mios-system pod restart (podman auto-update) queues mios-k3s.service. With
        Conflicts=mios-k3s.service that transaction stopped native k3s.service even though
        mios-k3s was then skipped by a condition (Dec 21: the PS5 voter, quorum lost). Each copy
        now skips itself with ExecCondition while the other is up or starting."""
        native = self.units["k3s.service"]
        # an etcd voter outranks the desktop and installs for CPU and disk (Dec 22 2.9 s stall)
        for svc in (native["Service"], self.containers["mios-k3s"]["Service"]):
            self.assertEqual((svc["CPUWeight"], svc["IOWeight"]), ("1000", "1000"))
        self.assertIn("CPUWeight=1000\nIOWeight=1000\n", (ROOT / "usr/lib/systemd/system/k3s.service").read_text())
        self.assertNotIn("Conflicts", native["Unit"], "Conflicts= stops native k3s on a pod restart")
        unit_file = (ROOT / "usr/lib/systemd/system/k3s.service").read_text()
        self.assertNotIn("Conflicts=mios-k3s.service", unit_file)
        pairs = ((native["Service"]["ExecCondition"], "mios-k3s.service"),
                 (self.containers["mios-k3s"]["Service"]["ExecCondition"], "k3s.service"))
        self.assertIn("ExecCondition=" + pairs[0][0], unit_file, "unit file matches the SSOT")
        with tempfile.TemporaryDirectory() as tmp:
            fake = Path(tmp) / "systemctl"
            fake.write_text('#!/bin/sh\nprintf "%s\\n" "$FAKE_STATE"\n')
            fake.chmod(0o755)
            env = dict(os.environ, PATH=f"{tmp}:{os.environ['PATH']}")
            for command, other in pairs:
                self.assertIn(f"ActiveState {other}", command)
                # systemd turns $$ into $ before running it
                argv = ["/bin/sh", "-c", command.split("-c ", 1)[1].strip("'").replace("$$", "$")]
                for state, runs in (("inactive", True), ("failed", True), ("active", False),
                                    ("activating", False), ("reloading", False), ("deactivating", False)):
                    with self.subTest(other=other, state=state):
                        rc = subprocess.run(argv, env=dict(env, FAKE_STATE=state)).returncode
                        self.assertEqual(rc == 0, runs, f"{other} {state}: rc {rc}")
                        self.assertIn(rc, (0, 1), "1-254 skips the unit; 255 or a signal fails it")

    # Quadlet refuses the whole unit for one key it does not know, so a typo here
    # is a service that does not exist. podman-container.unit(5), as the SSOT uses it.
    QUADLET_KEYS = set(
        "AddCapability AddDevice AddHost AutoUpdate ContainerName DropCapability Entrypoint Environment "
        "EnvironmentFile Exec GlobalArgs Group GroupAdd HealthCmd HealthInterval HealthRetries HealthStartPeriod "
        "HealthTimeout Image Label Mount Network NoNewPrivileges Pod PodmanArgs PublishPort Pull ReadOnly RunInit Secret "
        "SeccompProfile SecurityLabelDisable ShmSize StartWithPod Sysctl Tmpfs Ulimit User UserNS Volume WorkingDir".split()
    )

    def test_every_container_key_is_one_podman_knows(self):
        unknown = {
            f"{name}: {key}"
            for name, spec in self.containers.items()
            for part in (spec, *spec.get("engine", {}).values()) if isinstance(part, dict)
            for key in part.get("Container", {}) if key not in self.QUADLET_KEYS
        }
        self.assertEqual(unknown, set())

    def test_every_container_environment_file_has_a_full_path(self):
        # Podman has no "-" for an optional file. It looks for a folder named "-" beside the unit.
        files = {}
        for name, spec in self.containers.items():
            for part in (spec, *spec.get("engine", {}).values()):
                value = part.get("Container", {}).get("EnvironmentFile", []) if isinstance(part, dict) else []
                files.setdefault(name, []).extend([value] if isinstance(value, str) else value)
        self.assertEqual({n: f for n, v in files.items() for f in v if not f.startswith("/")}, {})

    def test_the_network_killing_policy_is_the_owners_to_install(self):
        unit = self.containers["mios-enforcer"]["Unit"]
        self.assertEqual(unit.get("ConditionDirectoryNotEmpty"), "/etc/tetragon/tetragon.tp.d")

    # Containers a WSL guest cannot run, each with the part of the machine it lacks.
    NOT_ON_WSL = {
        "mios-enforcer": "kernel tracepoints are restricted in the WSL kernel",
        "mios-radosgw": "serves a Ceph cluster, which needs disks of its own",
    }

    @staticmethod
    def starts_on_wsl(conditions) -> bool:
        """ConditionVirtualization= in a WSL guest, which systemd also counts as a container."""
        rows = [conditions] if isinstance(conditions, str) else list(conditions or [])

        def holds(row: str) -> bool:
            want = row.lstrip("|")
            return (want.lstrip("!") in ("wsl", "container", "yes")) != want.startswith("!")

        any_of = [holds(r) for r in rows if r.startswith("|")]
        return all(holds(r) for r in rows if not r.startswith("|")) and (any(any_of) or not any_of)

    def test_a_wsl_guest_runs_every_container_it_can(self):
        off = {
            name for name, spec in self.containers.items()
            if not self.starts_on_wsl(spec.get("Unit", {}).get("ConditionVirtualization"))
        }
        self.assertEqual(off, set(self.NOT_ON_WSL))
        # WSL has /dev/kvm: the libvirt network and image pool are set up there too.
        setup = self.units["mios-libvirtd-setup.service"]["Unit"]
        self.assertTrue(self.starts_on_wsl(setup["ConditionVirtualization"]))

    def test_k3s_native_unit_listens_on_ssot_port(self):
        text = (UNITS / "k3s.service").read_text(encoding="utf-8")
        start = directive(text, "ExecStart")
        self.assertEqual(len(start), 1)
        self.assertIn("--https-listen-port=${MIOS_PORTS_K3S_API}", start[0].split())
        # The variable must come from the resolver's bare env file, not stay unset.
        self.assertIn("-/etc/mios/install.env", directive(text, "EnvironmentFile"))

    def entrypoint_args(self, name: str) -> list[str]:
        # guacd and matchbox images ENTRYPOINT their own binary and append
        # Exec= as arguments; a leading program name is a positional argument
        # that ends option parsing (musl getopt / Go flag), so every port flag
        # after it is ignored and the daemon binds its upstream default.
        argv = self.quadlet_exec(name).split()
        self.assertTrue(
            argv[0].startswith("-"), f"{name}: Exec= must start with a flag, got {argv[0]!r}"
        )
        return argv

    def test_guacd_and_its_client_use_ssot_port(self):
        argv = self.entrypoint_args("mios-guacd.container")
        self.assertEqual(argv[argv.index("-l") + 1], self.ref("guacd"))
        text = (QUADLETS / "mios-guacd.container").read_text(encoding="utf-8")
        # The image's own healthcheck probes the upstream port.
        self.assertIn(self.ref("guacd"), " ".join(directive(text, "HealthCmd")))
        env = directive(
            (QUADLETS / "mios-guacamole.container").read_text(encoding="utf-8"), "Environment"
        )
        self.assertIn(f"GUACD_PORT={self.ref('guacd')}", env)

    def test_matchbox_uses_ssot_port(self):
        argv = self.entrypoint_args("mios-pxe-hub.container")
        address = argv[argv.index("-address") + 1]
        self.assertTrue(address.endswith(":" + self.ref("pxe_hub_api")), address)

    def test_guacamole_tomcat_listens_on_ssot_port(self):
        text = (QUADLETS / "mios-guacamole.container").read_text(encoding="utf-8")
        opts = [e for e in directive(text, "Environment") if e.startswith("CATALINA_OPTS=")]
        self.assertEqual(
            opts, [f"CATALINA_OPTS=-Dmios.guacamole.port={self.ref('guacamole_web')}"]
        )
        self.assertIn(
            "/usr/share/mios/guacamole/server.xml:/usr/local/tomcat/conf/server.xml:ro",
            directive(text, "Volume"),
        )
        server = ET.parse(ROOT / "usr/share/mios/guacamole/server.xml").getroot()
        connectors = server.findall("./Service/Connector")
        self.assertEqual([c.get("port") for c in connectors], ["${mios.guacamole.port}"])
        self.assertEqual(server.get("port"), "-1", "the shutdown port must not bind")

    def test_guacamole_reads_the_template_render_guacamole_writes(self):
        g = self.guacamole
        text = (QUADLETS / "mios-guacamole.container").read_text(encoding="utf-8")
        # The image takes GUACAMOLE_HOME as a template; user-mapping.xml in it is the
        # connection set `mios-gen render-guacamole` writes to /run/<runtime_dir>.
        self.assertIn(
            f"/run/{g['runtime_dir']}:{g['template_mount']}:ro,z", directive(text, "Volume")
        )
        env = directive(text, "Environment")
        self.assertIn(f"GUACAMOLE_HOME={g['template_mount']}", env)
        self.assertIn(f"SKIP_IF_UNAVAILABLE={g['skip_if_unavailable']}", env)
        self.assertEqual(directive(text, "RuntimeDirectory"), [g["runtime_dir"]])
        # Rendered as root before every start; "-": a failed render never blocks the service.
        self.assertIn(
            "-/usr/bin/mios-gen render-guacamole --root /", directive(text, "ExecStartPre")
        )


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
