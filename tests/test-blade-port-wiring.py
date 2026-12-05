#!/usr/bin/env python3
# AI-hint: Asserts the cluster/remote daemons bind the SSOT [ports] value instead of their upstream defaults: the native K3s unit (mios-k3s.service, ADR-0032) writes its API port [ports].k3s_api into config.yaml and runs as upstream K3s does (notify, KillMode=process), guacd on [ports].guacd with mios-guacamole pointed at it, matchbox on [ports].pxe_hub_api, guacamole Tomcat on [ports].guacamole_web, mios-guacamole reading the GUACAMOLE_HOME template render-guacamole writes ([guacamole]); image-entrypoint Exec= lines start with a flag so the port options are parsed. Each case is checked against the rendered unit the image ships. Also: every container uses only keys Quadlet knows, K3s starts no second copy of a Podman service, no unit names the retired HA role, and a WSL guest runs every container it can.
# AI-related: usr/share/mios/mios.toml, usr/lib/systemd/system/mios-k3s.service, usr/libexec/mios/mios-k3s, usr/share/mios/k3s/, usr/share/containers/systemd/mios-guacd.container, usr/share/containers/systemd/mios-guacamole.container, usr/share/containers/systemd/mios-pxe-hub.container
# AI-doc: usr/share/doc/mios/manual/tests.md
import importlib.machinery
import importlib.util
import re
import sys
import tomllib
import xml.etree.ElementTree as ET
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
QUADLETS = ROOT / "usr/share/containers/systemd"
UNITS = ROOT / "usr/lib/systemd/system"


def load_mios_k3s():
    loader = importlib.machinery.SourceFileLoader("mios_k3s_wiring", str(ROOT / "usr/libexec/mios/mios-k3s"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    sys.modules[loader.name] = module  # dataclasses look their module up while the class is made
    loader.exec_module(module)
    return module


def directive(text: str, key: str) -> list[str]:
    return [m.group(1).strip() for m in re.finditer(rf"^{key}=(.*)$", text, re.M)]


class BladePortWiring(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
            ssot = tomllib.load(f)
        cls.ssot = ssot
        cls.ports = ssot["ports"]
        cls.guacamole = ssot["guacamole"]
        cls.containers = ssot["containers"]
        cls.units = ssot["units"]

    def quadlet_exec(self, name: str) -> str:
        execs = directive((QUADLETS / name).read_text(encoding="utf-8"), "Exec")
        self.assertEqual(len(execs), 1, f"{name}: expected one Exec=")
        return execs[0]

    def test_k3s_server_config_listens_on_ssot_port(self):
        # K3s is native now; mios-k3s writes the listener into /etc/rancher/k3s/config.yaml.
        mod = load_mios_k3s()
        ident = mod.Identity(name="mios-b550", fqdn="", node_ip="100.64.0.10", peers={})
        role = mod.compute_role([], "mios-b550")
        text = mod.render_config(self.ssot, ident, role, selinux=False, labels=[])
        self.assertIn(f"https-listen-port: {self.ports['k3s_api']}\n", text)
        self.assertFalse((QUADLETS / "mios-k3s.container").exists(), "the K3s container is retired (ADR-0032)")
        self.assertNotIn("mios-k3s", self.containers)

    def test_the_trace_viewer_sends_its_own_traces_to_its_own_receiver(self):
        # Its default, 4317, has no listener here: it then logged a failed connection every few seconds.
        environment = dict(e.split("=", 1) for e in self.containers["mios-otelcol"]["Container"]["Environment"])
        port = environment["COLLECTOR_OTLP_GRPC_HOST_PORT"]
        self.assertEqual(environment.get("OTEL_EXPORTER_OTLP_ENDPOINT"), f"http://localhost{port}")

    def test_k3s_does_not_start_second_copies_of_the_services(self):
        # K3s deploys every manifest mios-k3s renders; none may run an image Podman already runs.
        folder = ROOT / "usr/share/mios/k3s"
        parts = sorted(p.name for p in folder.iterdir() if p.is_dir())
        self.assertEqual({p.name for p in folder.iterdir() if p.is_file()}, {"README.md"})
        podman_images = {str(spec.get("Container", {}).get("Image", "")) for spec in self.containers.values()}
        podman_images = {re.sub(r"^\$\{[A-Z0-9_]+:-(.*)\}$", r"\1", i) for i in podman_images}
        sidecars = self.ssot["image"]["sidecars"]
        for part in parts:
            for path in sorted((folder / part).iterdir()):
                # mios-k3s reads only the .yaml files and images.list; a part may explain itself in a README.
                self.assertRegex(path.name, r"^(\d\d-[a-z0-9-]+\.yaml|images\.list|README\.md)$", f"{part}/{path.name}")
                for var in re.findall(r"image:\s*\$\{MIOS_([A-Z0-9_]+)_IMAGE\}", path.read_text(encoding="utf-8")):
                    self.assertNotIn(sidecars[var.lower()], podman_images, f"{part}/{path.name} runs a Podman service's image")
        # The old K3s container mounted this folder into server/manifests: it stays a plain link.
        self.assertTrue((ROOT / "usr/share/mios/k3s-manifests").is_symlink())
        role = self.units["mios-k3s-master.target"]["Unit"]
        self.assertEqual((role["Requires"], role["Wants"]), ("multi-user.target", "mios-k3s.service"))
        self.assertEqual(self.units["mios-k3s-worker.target"]["Unit"]["Wants"], "mios-k3s.service")
        # The hybrid role no longer pulls a k3s-agent; mios-k3s.service is enabled by the preset.
        self.assertNotIn("Wants", self.units["mios-hybrid.target"]["Unit"])

    def test_no_unit_names_the_retired_ha_role_or_pacemaker(self):
        for name in ("k3s.service", "mios-ha-bootstrap.service", "mios-ha-node.target"):
            self.assertNotIn(name, self.units)
            self.assertFalse((UNITS / name).exists(), name)
        for name, spec in self.units.items():
            for section in (spec.values() if isinstance(spec, dict) else ()):
                if isinstance(section, dict):
                    for key in ("Conflicts", "Wants", "Requires", "After"):
                        value = str(section.get(key, ""))
                        self.assertNotRegex(value, r"mios-ha-node|k3s-agent|pacemaker|corosync|pcsd", f"{name} {key}")
        self.assertNotIn("ha", self.ssot["packages"])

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

    def test_k3s_native_unit_runs_like_upstream_through_mios_k3s(self):
        text = (UNITS / "mios-k3s.service").read_text(encoding="utf-8")
        self.assertEqual(directive(text, "ExecStart"), ["/usr/libexec/mios/mios-k3s start"])
        # A K3s restart or a lost store must not end every pod and VM on the machine.
        for key, value in (("Type", "notify"), ("KillMode", "process"), ("Delegate", "yes"),
                           ("LimitNOFILE", "1048576"), ("TasksMax", "infinity"), ("TimeoutStartSec", "0")):
            self.assertEqual(directive(text, key), [value], key)
        # The join token reaches k3s as K3S_TOKEN; the file holds KEY=value, not a bare token.
        self.assertIn("-/etc/mios/secrets/k3s.env", directive(text, "EnvironmentFile"))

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
        self.assertEqual(argv[argv.index("-l") + 1], str(self.ports["guacd"]))
        text = (QUADLETS / "mios-guacd.container").read_text(encoding="utf-8")
        # The image's own healthcheck probes the upstream port.
        self.assertIn(str(self.ports["guacd"]), " ".join(directive(text, "HealthCmd")))
        env = directive(
            (QUADLETS / "mios-guacamole.container").read_text(encoding="utf-8"), "Environment"
        )
        self.assertIn(f"GUACD_PORT={self.ports['guacd']}", env)

    def test_matchbox_uses_ssot_port(self):
        argv = self.entrypoint_args("mios-pxe-hub.container")
        address = argv[argv.index("-address") + 1]
        self.assertEqual(address.rsplit(":", 1)[1], str(self.ports["pxe_hub_api"]))

    def test_guacamole_tomcat_listens_on_ssot_port(self):
        text = (QUADLETS / "mios-guacamole.container").read_text(encoding="utf-8")
        opts = [e for e in directive(text, "Environment") if e.startswith("CATALINA_OPTS=")]
        self.assertEqual(
            opts, [f"CATALINA_OPTS=-Dmios.guacamole.port={self.ports['guacamole_web']}"]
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
