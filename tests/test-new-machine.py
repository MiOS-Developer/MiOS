#!/usr/bin/env python3
# AI-hint: What a machine needs to work straight from the repository, where the first machines were set up by hand: graphics card names, container privileges and settings.
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-gpu-roles
import contextlib
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


class GraphicsCardNames(unittest.TestCase):
    """mios-gpu-roles aliases: the desktop session opens /dev/dri/igpu, which no distribution rule creates."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = pathlib.Path(self.tmp.name)
        (self.dir / "bin").mkdir()
        (self.dir / "dev/dri").mkdir(parents=True)
        udevadm = self.dir / "bin/udevadm"
        udevadm.write_text("#!/bin/sh\necho \"$@\" >> " + str(self.dir / "udevadm.log") + "\n")
        udevadm.chmod(0o755)

    def card(self, number, address, vendor="0x1af4", vram=None, boot=False, pci=True):
        dev = self.dir / "sys/devices" / address
        (dev / "drm" / f"card{number}").mkdir(parents=True)
        if pci:
            (dev / "class").write_text("0x030000\n")
            (dev / "vendor").write_text(vendor + "\n")
            (dev / "device").write_text("0x1234\n")
            (dev / "boot_vga").write_text("1\n" if boot else "0\n")
            if vram is not None:
                (dev / "mem_info_vram_total").write_text(str(vram << 20) + "\n")
            bus = self.dir / "sys/bus/pci/devices"
            bus.mkdir(parents=True, exist_ok=True)
            (bus / address).symlink_to(dev)
        drm = self.dir / "sys/class/drm" / f"card{number}"
        drm.mkdir(parents=True)
        (drm / "device").symlink_to(dev)
        (self.dir / "sys/bus/pci/devices").mkdir(parents=True, exist_ok=True)

    def names(self):
        rule = self.dir / "run/aliases.rules"
        env = dict(os.environ, PATH=f"{self.dir}/bin:/usr/bin:/bin", MIOS_SYSFS=str(self.dir / "sys"),
                   MIOS_DEV=str(self.dir / "dev"), MIOS_GPU_ALIAS_RULE=str(rule), MIOS_GPU_ROLES_CONF="/nonexistent")
        run = subprocess.run(["bash", str(ROOT / "usr/libexec/mios/mios-gpu-roles"), "aliases"],
                             env=env, capture_output=True, text=True, timeout=30)
        self.assertEqual(run.returncode, 0, run.stderr)
        found = {}
        for line in (rule.read_text() if rule.exists() else "").splitlines():
            if line.startswith("SUBSYSTEM"):
                found[line.split('SYMLINK+="dri/')[1].rstrip('"')] = line.split('KERNELS=="')[1].split('"')[0]
        return found

    def test_processor_graphics_run_the_desktop_beside_a_discrete_card(self):
        self.card(0, "0000:01:00.0", vendor="0x10de", boot=True)
        self.card(1, "0000:7a:00.0", vendor="0x1002", vram=512)
        self.assertEqual(self.names(), {"igpu": "0000:7a:00.0", "dgpu": "0000:01:00.0"})

    def test_a_machine_with_only_a_discrete_card_still_gets_a_desktop(self):
        self.card(0, "0000:01:00.0", vendor="0x10de")
        self.card(1, "0000:02:00.0", vendor="0x10de", boot=True)
        self.assertEqual(self.names()["igpu"], "0000:02:00.0")

    def test_a_virtual_machine_display_without_a_pci_address(self):
        self.card(0, "virtio0", pci=False)
        self.assertEqual(self.names(), {"igpu": "virtio0"})

    def test_names_made_by_the_owner_are_kept(self):
        self.card(0, "0000:7a:00.0", vendor="0x1002", vram=512)
        (self.dir / "dev/dri/igpu").write_text("")
        self.assertEqual(self.names(), {})
        self.assertFalse((self.dir / "udevadm.log").exists())

    def test_a_machine_without_a_card_is_not_an_error(self):
        (self.dir / "sys/bus/pci/devices").mkdir(parents=True)
        self.assertEqual(self.names(), {})

    def test_every_boot_names_the_cards_before_the_login_screen(self):
        unit = SSOT["units"]["mios-gpu-roles.service"]
        self.assertIn("display-manager.service", unit["Unit"]["Before"])
        self.assertEqual(unit["Service"]["ExecStart"], "/usr/libexec/mios/mios-gpu-roles aliases")
        presets = (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text().splitlines()
        self.assertIn("enable mios-gpu-roles.service", presets)
        for profile in SSOT["desktop"]["hyprland"]["hardware_profiles"].values():
            self.assertIn(profile["device"], ("/dev/dri/igpu", "/dev/dri/dgpu"))


class ContainerImageStore(unittest.TestCase):
    """automation/34-render-quadlets.sh: podman refuses every container whose extra image store does not exist."""

    def run_stage(self, systemd=True, ostree=False, existing=False):
        text = (ROOT / "automation/34-render-quadlets.sh").read_text(encoding="utf-8")
        function = text[text.index("ensure_image_store() {"):]
        function = function[:function.index("\n}\n") + 3]
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "usr/lib/bootc").mkdir(parents=True)
            (root / "run").mkdir()
            if systemd:
                (root / "run/systemd/system").mkdir(parents=True)
            if ostree:
                (root / "run/ostree-booted").touch()
            target = root / "sysroot/ostree/bootc/storage"
            if existing:
                (target / "overlay-images").mkdir(parents=True)
            (root / "usr/lib/bootc/storage").symlink_to("../../../sysroot/ostree/bootc/storage")
            subprocess.run(["bash", "-euo", "pipefail", "-c", "mios_ok() { :; }\n" + function
                            + '\nensure_image_store "$1/usr/lib/bootc/storage" "$1/run"', "_", tmp], check=True, timeout=30)
            return target.is_dir(), sorted(p.name for p in target.iterdir()) if target.is_dir() else []

    def test_a_converted_machine_gets_an_empty_store(self):
        self.assertEqual(self.run_stage(), (True, []))

    def test_image_builds_and_bootc_hosts_are_left_alone(self):
        self.assertEqual(self.run_stage(systemd=False), (False, []))
        self.assertEqual(self.run_stage(ostree=True), (False, []))
        self.assertEqual(self.run_stage(existing=True), (True, ["overlay-images"]))

    def test_the_store_the_stage_creates_is_the_one_the_containers_use(self):
        text = (ROOT / "automation/34-render-quadlets.sh").read_text(encoding="utf-8")
        self.assertIn('ensure_image_store "${MIOS_BUILD_BAKE_ADDITIONAL_IMAGE_STORE:?', text)
        store = SSOT["build"]["bake"]["additional_image_store"]
        quadlets = list((ROOT / "usr/share/containers/systemd").glob("*.container"))
        self.assertTrue(any("--storage-opt=additionalimagestore=" + store in q.read_text(encoding="utf-8") for q in quadlets))


class PodmanServices(unittest.TestCase):
    def test_no_service_that_runs_podman_blocks_its_selinux_transition(self):
        """With NoNewPrivileges podman stays in init_t and an enforcing machine denies it every container."""
        blocked = []
        for name, unit in SSOT["units"].items():
            service = unit.get("Service", {}) if isinstance(unit, dict) else {}
            commands = [str(value) for key, value in service.items() if key.startswith("Exec")]
            if any("/podman run" in command for command in commands) \
                    and str(service.get("NoNewPrivileges", "no")).lower() in ("yes", "true", "1", "on"):
                blocked.append(name)
        self.assertEqual(blocked, [])


class PageReader(unittest.TestCase):
    def test_a_machine_busy_with_models_still_reads_web_pages(self):
        """The page reader refuses work above MAX_RAM and MAX_CPU (80% unless set); a loaded model alone exceeds that."""
        for name in ("mios-webtools-firecrawl-api", "mios-webtools-firecrawl-worker"):
            values = dict(entry.split("=", 1) for entry in SSOT["containers"][name]["Container"]["Environment"])
            self.assertGreaterEqual(float(values.get("MAX_RAM", 0.8)), 0.95, name)
            self.assertGreaterEqual(float(values.get("MAX_CPU", 0.8)), 0.95, name)


class Conversations(unittest.TestCase):
    def test_a_long_conversation_fits_the_models_that_answer_it(self):
        """Old turns are dropped at [memory].n_ctx; 8000 forgot a conversation the models could still hold."""
        limit = SSOT["memory"]["n_ctx"]
        self.assertGreaterEqual(limit, 24576)
        self.assertLessEqual(limit, min(SSOT["llamacpp"]["cpu_node_context"], SSOT["llamacpp"]["heavy_context"]))


class RemoteDesktopCertificate(unittest.TestCase):
    def test_apple_clients_accept_the_certificate_a_new_machine_makes(self):
        """They refuse a TLS server certificate that is valid for more than 825 days or is marked as an authority."""
        text = (ROOT / "usr/libexec/mios/mios-rdp").read_text(encoding="utf-8")
        function = text[text.index("ensure_cert() {"):]
        function = function[:function.index("\n}\n") + 3]
        with tempfile.TemporaryDirectory() as tmp:
            user = subprocess.run(["id", "-un"], capture_output=True, text=True, check=True).stdout.strip()
            days = str(SSOT["remote"]["rdp"]["cert_days"])
            subprocess.run(["bash", "-euo", "pipefail", "-c", "log() { :; }; RDP_CERT_DIR=; RDP_CERT_DAYS=\n" + function
                            + '\nensure_cert "$1/tls" "$2" "$3"', "_", tmp, user, days], check=True, timeout=120)
            cert = tmp + "/tls/cert.pem"
            show = subprocess.run(["openssl", "x509", "-in", cert, "-noout", "-text"], capture_output=True, text=True, check=True).stdout
            self.assertIn("CA:FALSE", show)
            long = subprocess.run(["openssl", "x509", "-in", cert, "-noout", "-checkend", str(826 * 86400)], capture_output=True)
            self.assertNotEqual(long.returncode, 0, "valid for more than 825 days")


class SecureShell(unittest.TestCase):
    """The sshd settings every machine shares (usr/lib/ssh/sshd_config.d)."""

    def test_phone_apps_can_connect(self):
        """They crash on mlkem and sntrup key exchanges; each existing machine left them out by hand."""
        def offered(path):
            lines = (ROOT / path).read_text(encoding="utf-8").splitlines()
            return [line.split()[1] for line in lines if line.startswith("KexAlgorithms ")]
        shared = offered("usr/lib/ssh/sshd_config.d/50-mios-hardened.conf")
        self.assertEqual(len(shared), 1)
        self.assertNotRegex(shared[0], "mlkem|sntrup")
        self.assertIn("curve25519-sha256", shared[0].split(","))
        self.assertEqual(shared, offered("usr/share/mios/arm-blade/01-mios-arm-blade.conf"))

    @unittest.skipUnless(shutil.which("sshd") and shutil.which("ssh-keygen"), "needs OpenSSH")
    def test_passwords_work_from_the_chosen_networks_only(self):
        """The rules 46-sshd-port.sh writes for [ssh].login_networks, read by the real sshd with the key-only policy."""
        stage = (ROOT / "automation/46-sshd-port.sh").read_text(encoding="utf-8")
        function = stage[stage.index("password_login_rules() {"):]
        function = function[:function.index("\n}\n") + 3]
        with tempfile.TemporaryDirectory() as tmp:
            rules = subprocess.run(["bash", "-eu", "-c", function + "\npassword_login_rules 100.64.0.0/10,fd7a:115c:a1e0::/48"],
                                   capture_output=True, text=True, check=True).stdout
            (pathlib.Path(tmp) / "04.conf").write_text(rules)
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", tmp + "/key"], check=True)
            config = pathlib.Path(tmp) / "sshd_config"
            config.write_text(f"HostKey {tmp}/key\nInclude {tmp}/04.conf\nInclude {ROOT}/usr/lib/ssh/sshd_config.d/50-mios-hardened.conf\n")

            def allowed(user, address):
                shown = subprocess.run([shutil.which("sshd"), "-T", "-f", str(config), "-C", f"user={user},host=h,addr={address}"],
                                       capture_output=True, text=True)
                self.assertEqual(shown.returncode, 0, shown.stderr)
                values = dict(line.split(" ", 1) for line in shown.stdout.lower().splitlines() if " " in line)
                return values["passwordauthentication"], values["authenticationmethods"]

            self.assertEqual(allowed("user", "100.64.1.2"), ("yes", "any"))
            self.assertEqual(allowed("user", "fd7a:115c:a1e0::5"), ("yes", "any"))
            self.assertEqual(allowed("user", "192.168.1.9"), ("no", "publickey"))
            self.assertEqual(allowed("root", "100.64.1.2"), ("no", "publickey"))


class RemoteSignIn(unittest.TestCase):
    """automation/74-bake-remote-login.sh: miosd closes every interactive SSH login without this program."""

    def run_stage(self, cargo, installed=None):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "bin").mkdir()
            revision = SSOT["terminal"]["remote_login"]["greetd_source_revision"]
            stubs = {
                "git": 'case "$*" in "init -q "*) mkdir -p "$3";; *rev-parse*) echo ' + revision + ";; esac",
                "cargo": cargo,
                "dnf": "exit 0", "dnf5": "exit 0", "rpm": "exit 0",
            }
            for name, body in stubs.items():
                (root / "bin" / name).write_text("#!/bin/bash\n" + body + "\n")
                (root / "bin" / name).chmod(0o755)
            program = root / SSOT["terminal"]["remote_login"]["greetd"].lstrip("/")
            getter = root / "bin/getter"
            getter.write_text("#!/usr/bin/env python3\nimport sys, tomllib\nd = tomllib.load(open(" + repr(str(ROOT / "usr/share/mios/mios.toml"))
                              + ", 'rb'))\nfor k in sys.argv[1].split('.') + [sys.argv[2]]: d = d[k]\n"
                              + ("if sys.argv[2] == 'greetd_sha256': import hashlib; d = hashlib.sha256(open(" + repr(str(program)) + ", 'rb').read()).hexdigest()\n" if installed else "")
                              + "print('/nonexistent' if sys.argv[2] == 'cargo_home' else d)\n")
            getter.chmod(0o755)
            if installed:
                program.parent.mkdir(parents=True)
                program.write_text(installed)
            env = dict(os.environ, PATH=f"{tmp}/bin:/usr/bin:/bin", GREETD_DESTDIR=tmp, MIOS_TOML_GET=str(getter))
            run = subprocess.run(["bash", str(ROOT / "automation/74-bake-remote-login.sh")], env=env, capture_output=True, text=True, timeout=120)
            policy = root / "usr/lib/mios/mios.d/20-remote-login.toml"
            return (run, tomllib.loads(policy.read_text())["terminal"]["remote_login"] if policy.exists() else None,
                    program.read_bytes() if program.exists() else None)

    BUILD = ('[ "$1" = build ] || exit 0; mkdir -p target/release; printf \'#!/bin/bash\\necho "{\\\\"source_revision\\\\":\\\\"%s\\\\"}"\\n\' "'
             + SSOT["terminal"]["remote_login"]["greetd_source_revision"] + '" > target/release/greetd; chmod +x target/release/greetd')

    def test_a_new_machine_accepts_the_program_it_built(self):
        run, policy, program = self.run_stage(self.BUILD)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(policy, {"greetd_sha256": hashlib.sha256(program).hexdigest()})

    def test_a_failed_build_does_not_lock_ssh_logins_out(self):
        run, policy, program = self.run_stage("exit 1")
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual((policy, program), ({"enabled": False}, None))

    def test_an_accepted_program_is_kept(self):
        run, policy, program = self.run_stage("exit 1", installed="present")
        self.assertEqual((run.returncode, policy, program), (0, None, b"present"))

    def test_every_install_runs_the_stage(self):
        phases = [entry["script"] for entry in SSOT["build"]["phases"]["list"]]
        self.assertIn("74-bake-remote-login.sh", phases)


class ProgramTrust(unittest.TestCase):
    """automation/87-program-trust.sh: fapolicyd refuses every program that is neither from an RPM nor in its trust list."""

    def run_stage(self, live="1", state="enabled", miosd="exit 0"):
        with tempfile.TemporaryDirectory() as tmp:
            for name, body in {"systemctl": "echo " + state, "fapolicyd-cli": "exit 1",
                               "miosd": 'echo "$*" >> ' + tmp + "/calls; " + miosd}.items():
                (pathlib.Path(tmp) / name).write_text("#!/bin/sh\n" + body + "\n")
                (pathlib.Path(tmp) / name).chmod(0o755)
            env = dict(os.environ, PATH=f"{tmp}:/usr/bin:/bin", MIOS_MIOSD_BIN=tmp + "/miosd", MIOS_LIVE_APPLY=live)
            run = subprocess.run(["bash", str(ROOT / "automation/87-program-trust.sh")], env=env, capture_output=True, text=True, timeout=60)
            calls = pathlib.Path(tmp) / "calls"
            return run.returncode, calls.read_text().splitlines() if calls.exists() else []

    def test_a_converted_machine_records_its_programs(self):
        self.assertEqual(self.run_stage(), (0, ["harden --refresh-trust-only"]))

    def test_a_failure_is_reported(self):
        self.assertNotEqual(self.run_stage(miosd="exit 1")[0], 0)

    def test_image_builds_and_machines_without_fapolicyd_are_skipped(self):
        self.assertEqual(self.run_stage(live="0"), (0, []))
        self.assertEqual(self.run_stage(state="masked"), (0, []))

    def test_it_runs_after_every_stage_that_installs_programs(self):
        stages = [entry["script"] for entry in SSOT["build"]["phases"]["list"]]
        place = stages.index("87-program-trust.sh")
        for script in stages[place + 1:]:
            text = (ROOT / "automation" / script).read_text(encoding="utf-8")
            self.assertNotRegex(text, r"install [^\n]*(/usr/libexec/mios|/usr/bin)/", script)


class CodingAgent(unittest.TestCase):
    def test_it_asks_the_local_model_not_the_cluster_api(self):
        """Its settings named port 8450, which is the Kubernetes API; only the X570 had been corrected, by hand."""
        for path in ("etc/mios/opencode/opencode.json", "usr/share/mios/opencode/opencode.json"):
            provider = json.loads((ROOT / path).read_text(encoding="utf-8"))["provider"]["local"]
            self.assertEqual(provider["options"]["baseURL"], f"http://localhost:{SSOT['ports']['llm_light']}/v1", path)


class ServiceAccounts(unittest.TestCase):
    def test_they_do_not_take_over_the_desktop(self):
        """The mios and mios-ai accounts keep a service manager running, which starts every enabled user service."""
        for name in ("mios-inputd.service", "mios-computer-use-server.service"):
            self.assertEqual(SSOT["user_units"][name]["Unit"].get("ConditionUser"), "!@system", name)


class UsbApprovals(unittest.TestCase):
    """mios-usbguard --sync-peers: a USB device the owner approved on one machine is approved on all.

    Three machines with real SSH host keys. USBGuard, the tailnet and the way to the other machines are simulated."""

    HASH = "A" * 43 + "="
    DEVICE = f'allow id 1111:0001 serial "S1" hash "{HASH}"'  # the port belongs to one machine
    # As `usbguard allow-device -p` writes it; the name must not be mistaken for attributes.
    NATIVE = (f'allow id 1111:0001 serial "S1" name "x serial \\"S2\\" hash " hash "{HASH}" parent-hash "{HASH}" via-port "1-7" '
              'with-interface { 01:01:20 03:00:00 } with-connect-type "hotplug"')

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.tmp = pathlib.Path(folder.name)
        loader = importlib.machinery.SourceFileLoader("mios_usbguard", str(ROOT / "usr/libexec/mios/mios-usbguard"))
        self.guard = importlib.util.module_from_spec(importlib.util.spec_from_loader("mios_usbguard", loader))
        loader.exec_module(self.guard)
        self.run_real = self.guard._run
        self.now, self.off, self.rules, self.refused, self.alone = 1_800_000_000, set(), {}, [], False
        self.group, self.out = os.getgid(), ""   # the owner's private group: this login's, so it may chown to it
        self.nodes, known_hosts = {}, ""
        for number, name in enumerate(("mios-a", "mios-b", "mios-c"), 1):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", self.tmp / name], check=True)
            known_hosts += f"[100.64.0.{number}]:8100 {(self.tmp / (name + '.pub')).read_text()}"
            self.nodes[name] = {"DNSName": f"{name}.example.ts.net.", "OS": "linux", "UserID": 9, "Tags": ["tag:mios-blade"],
                                "TailscaleIPs": ["fd7a::1", f"100.64.0.{number}"]}
            self.rules[name] = {1: "allow with-interface match-all { 03:*:* }"}
        (self.tmp / "known_hosts").write_text(known_hosts)
        self.config = {"security": {"usb_approvals": {"machines": list(self.nodes), "max_age_s": 3600}}, "ports": {"ssh": 8100},
                       "terminal": {"sessions": {"known_hosts_file": str(self.tmp / "known_hosts"), "mesh_identity_file": "~/k"}},
                       "identity": {"username": "user"}}

    def sync(self, *names):
        """One run on each machine, in this order."""
        for name in names:
            self.now += 60
            rules = self.rules[name]

            def run(*command, text=""):
                if command[0] == "ssh-keygen":
                    return self.run_real(*command, text=text)
                if command[:2] == ("usbguard", "list-rules"):
                    return "".join(f"{number}: {rule}\n" for number, rule in rules.items())
                if command[:2] == ("usbguard", "append-rule"):
                    rules[max(rules) + 1] = command[2]
                elif command[:2] == ("usbguard", "remove-rule"):
                    del rules[int(command[2])]
                elif command[0] == "tailscale":
                    if self.alone:
                        raise FileNotFoundError("tailscale")
                    peers = {n: dict(node, Online=n not in self.off) for n, node in self.nodes.items() if n != name}
                    return json.dumps({"Self": self.nodes[name], "Peer": peers})
                else:
                    self.assertEqual(command[0], "runuser")
                    peer = next(n for n, node in self.nodes.items() if node["TailscaleIPs"][1] in command)
                    return (self.tmp / f"{peer}.json").read_text()
                return ""

            config = dict(self.config, ssh={"host_ca": {"host_key_file": str(self.tmp / f"{name}.pub")}})
            sys.path.insert(0, str(ROOT / "usr/lib/mios"))
            out = io.StringIO()
            with mock.patch.multiple(self.guard, _run=run, APPROVALS=str(self.tmp / f"{name}.json"),
                                     _owner_group=lambda _config: self.group,
                                     log_security_event=lambda event, details: self.refused.append((event, details["machine"]))), \
                    mock.patch("time.time", return_value=self.now), mock.patch("mios_toml.base_view", return_value=config), \
                    mock.patch("mios_fleet_peers.load_policy", return_value={"tag:mios-blade"}), \
                    contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
                self.assertEqual(self.guard.sync_peers(), 0)
            self.out += out.getvalue()

    def has(self, name):
        return [rule for number, rule in self.rules[name].items() if number > 1]

    def sign(self, name, payload):
        signature = self.run_real("ssh-keygen", "-Y", "sign", "-f", str(self.tmp / name), "-n", self.guard.NAMESPACE, text=payload)
        (self.tmp / "mios-a.json").write_text(json.dumps({"payload": payload, "signature": signature}))

    def test_an_approval_becomes_one_exact_rule_on_the_others(self):
        self.rules["mios-a"][2] = self.NATIVE
        self.sync("mios-a", "mios-b", "mios-c", "mios-a", "mios-b")
        self.assertEqual((self.has("mios-a"), self.has("mios-b"), self.has("mios-c")), ([self.NATIVE], [self.DEVICE], [self.DEVICE]))
        self.assertEqual(self.refused, [])

    def test_general_rules_and_built_in_devices_stay_where_they_are(self):
        self.rules["mios-a"].update({2: "allow id 1111:0002", 3: "allow id 1111:0003 with-interface match-all { 01:*:* }",
                                     4: 'allow id 1111:0004 serial "S"', 5: self.NATIVE.replace("hotplug", "hardwired"),
                                     6: self.DEVICE.replace("allow", "block"), 7: self.DEVICE + " if true",
                                     8: self.NATIVE.replace("hotplug", "not used")})
        self.sync("mios-a", "mios-b")
        self.assertEqual(self.has("mios-b"), [])

    def test_a_removal_on_any_machine_counts_everywhere_until_the_next_approval(self):
        self.rules["mios-a"][2] = self.NATIVE
        self.rules["mios-c"][2] = self.NATIVE.replace("hotplug", "unknown")  # the same device, approved there too
        self.sync("mios-a", "mios-b", "mios-c")
        del self.rules["mios-b"][2]
        self.sync("mios-b", "mios-c", "mios-a", "mios-b")
        self.assertEqual([self.has(name) for name in self.nodes], [[], [], []])
        self.rules["mios-c"][9] = self.DEVICE
        self.sync("mios-c", "mios-a", "mios-b")
        self.assertEqual([self.has(name) for name in self.nodes], [[self.DEVICE]] * 3)

    def test_a_new_rule_for_a_device_does_not_remove_it_elsewhere(self):
        # Its hash is another one on a slower port, and a machine may keep only the newest rule.
        self.rules["mios-a"][2], other = self.DEVICE, self.DEVICE.replace("A" * 43, "B" * 43)
        self.sync("mios-a", "mios-b")
        self.rules["mios-b"] = {1: self.rules["mios-b"][1], 3: other}
        self.sync("mios-b", "mios-a", "mios-b")
        self.assertEqual((self.has("mios-a"), sorted(self.has("mios-b"))), ([self.DEVICE, other], [self.DEVICE, other]))

    def test_an_empty_rules_file_removes_nothing_elsewhere(self):
        self.rules["mios-a"][2] = self.DEVICE
        self.sync("mios-a", "mios-b")
        kept, self.rules["mios-b"] = self.rules["mios-b"], {}      # a crash left an empty rules.conf
        with self.assertRaises(SystemExit):
            self.sync("mios-b")
        self.sync("mios-a")
        self.assertEqual(self.has("mios-a"), [self.DEVICE])
        self.rules["mios-b"] = kept
        self.sync("mios-b", "mios-a")
        self.assertEqual((self.has("mios-a"), self.has("mios-b")), ([self.DEVICE], [self.DEVICE]))

    def test_a_broken_list_does_not_stop_the_others(self):
        self.rules["mios-c"][2] = self.DEVICE
        self.sync("mios-c")
        for removed in ('{"id 1111:0001 serial \\"S1\\"": Infinity}', "[" * 100_000):
            self.sign("mios-a", f'{{"time": {self.now}, "approved": {{}}, "removed": {removed}}}')
            self.refused = []
            self.sync("mios-b")
            self.assertEqual((self.has("mios-b"), self.refused), ([self.DEVICE], [("usb_approval_refused", "mios-a")]))

    def test_it_runs_with_any_number_of_machines(self):
        self.rules["mios-a"][2] = self.NATIVE
        self.off = {"mios-b", "mios-c"}
        self.sync("mios-a")
        self.alone = True
        self.sync("mios-a")
        self.assertEqual(self.has("mios-a"), [self.NATIVE])
        self.alone, self.off = False, set()
        self.sync("mios-a", "mios-b")
        self.assertEqual(self.has("mios-b"), [self.DEVICE])

    def test_a_machine_that_is_off_catches_up(self):
        self.rules["mios-a"][2] = self.DEVICE
        self.sync("mios-a", "mios-b", "mios-c")
        self.off = {"mios-a"}
        del self.rules["mios-b"][2]
        self.sync("mios-b", "mios-c")
        self.off = {"mios-b"}          # the machine it was removed on is off; the third one passes it on
        self.sync("mios-a")
        self.assertEqual(self.has("mios-a"), [])

    def test_an_approval_comes_only_from_the_machine_it_was_made_on(self):
        self.rules["mios-a"][2] = self.DEVICE
        self.sync("mios-a", "mios-b")
        self.off = {"mios-a"}
        self.sync("mios-c")
        self.assertEqual((self.has("mios-b"), self.has("mios-c")), ([self.DEVICE], []))
        self.off = set()
        self.sync("mios-c")
        self.assertEqual(self.has("mios-c"), [self.DEVICE])

    def test_a_device_this_machine_blocks_stays_blocked(self):
        self.rules["mios-a"][2], self.rules["mios-b"][2] = self.DEVICE, "block id 1111:0001"
        self.sync("mios-a", "mios-b")
        self.assertEqual(self.has("mios-b"), ["block id 1111:0001"])

    def test_only_named_machines_of_this_owner_and_tailnet_count(self):
        self.rules["mios-a"][2] = self.DEVICE
        self.sync("mios-a")
        node = self.nodes["mios-a"]
        for change in ({"DNSName": "mios-a.other.ts.net."}, {"Tags": ["tag:mios"]}, {"Tags": None, "UserID": 8}):
            self.nodes["mios-a"], self.refused = {**node, **change}, []
            self.sync("mios-b")
            self.assertEqual((self.has("mios-b"), self.refused), ([], [("usb_approval_refused", "mios-a")]), change)
        self.nodes["mios-a"], self.refused = node, []
        self.config["security"]["usb_approvals"]["machines"].remove("mios-a")
        self.sync("mios-b")
        self.assertEqual((self.has("mios-b"), self.refused), ([], [("usb_approval_refused", "mios-a")]))

    def test_unsigned_old_and_general_approvals_are_refused(self):
        def payload(rule=self.DEVICE, age=0):
            return json.dumps({"time": self.now - age, "approved": {rule: [self.now, ""]}, "removed": {}})
        self.sync("mios-b")
        for signer, text in (("mios-c", payload()), ("mios-a", payload(age=7200)), ("mios-a", payload(age=-7200)),
                             ("mios-a", payload("allow id 1111:0001")), ("mios-a", payload(self.NATIVE)), ("mios-a", "[]"),
                             ("mios-a", payload("allow id *:* " + self.DEVICE[19:])), ("mios-a", payload(self.DEVICE + "\nallow"))):
            self.sign(signer, text)
            self.refused = []
            self.sync("mios-b")
            self.assertEqual((self.has("mios-b"), self.refused), ([], [("usb_approval_refused", "mios-a")]), text)
        self.sign("mios-a", payload())
        (self.tmp / "mios-a.json").write_text((self.tmp / "mios-a.json").read_text().replace("S1", "S2"))  # changed after signing
        self.sync("mios-b")
        self.assertEqual(self.has("mios-b"), [])
        self.sign("mios-a", payload())
        self.sync("mios-b")
        self.assertEqual(self.has("mios-b"), [self.DEVICE], "the same approval counts once it is signed and recent")

    # The trusted keys of `mios-keys enrol` (ADR-0033 D4.1), as `usbguard list-rules` prints them.
    STICK = f'allow id 0781:5581 serial "4C530001" hash "{"S" * 43}=" label "mios-key:stick"'
    FIDO = f'allow id 1050:0407 hash "{"F" * 43}=" label "mios-key:fido2"'

    def test_the_trusted_keys_spread_with_their_label(self):
        # Owner decision of 5 December 04:50: trusted-key approvals spread through the USB approvals sharing.
        self.rules["mios-a"].update({2: self.STICK, 3: self.FIDO})
        self.sync("mios-a", "mios-b", "mios-c")
        self.assertEqual((sorted(self.has("mios-b")), sorted(self.has("mios-c"))),
                         (sorted([self.STICK, self.FIDO]),) * 2)
        self.assertEqual(self.refused, [])
        del self.rules["mios-a"][2]               # enrolled again elsewhere, or removed: gone everywhere
        self.sync("mios-a", "mios-b", "mios-c")
        self.assertEqual((self.has("mios-b"), self.has("mios-c")), ([self.FIDO], [self.FIDO]))

    def test_other_labels_and_other_devices_without_a_serial_stay_where_they_are(self):
        self.rules["mios-a"].update({2: self.DEVICE + ' label "mine"', 3: self.FIDO.replace("fido2", "stick"),
                                     4: self.FIDO.replace(' label "mios-key:fido2"', ""),
                                     5: self.STICK.replace("mios-key:stick", "mios-key:phone")})
        self.sync("mios-a", "mios-b")
        self.assertEqual(self.has("mios-b"), [])

    def test_the_signed_list_is_readable_by_the_owners_login_only_and_logs_name_no_key_serial(self):
        # Owner default: the key stick's serial and hash are readable by the owner's login only.
        self.rules["mios-a"][2] = self.STICK
        self.sync("mios-a", "mios-b")
        for name in ("mios-a", "mios-b"):
            info = (self.tmp / f"{name}.json").stat()
            self.assertEqual((oct(info.st_mode & 0o777), info.st_gid), (oct(0o640), os.getgid()), name)
        self.assertIn("mios-key:stick", self.out)
        self.assertNotIn("4C530001", self.out)
        self.group = None                          # the owner's login shares its group: root's only, not shared
        self.sync("mios-a")
        self.assertEqual(oct((self.tmp / "mios-a.json").stat().st_mode & 0o777), oct(0o600))

    def test_every_machine_runs_it_and_the_old_timers_are_gone(self):
        service = SSOT["units"]["mios-usb-approvals.service"]["Service"]
        self.assertEqual(service["ExecStart"], "/usr/libexec/mios/mios-usbguard --sync-peers")
        self.assertIn("disable --now", service["ExecStartPre"])
        self.assertIn("enable mios-usb-approvals.timer", (ROOT / "usr/lib/systemd/system-preset/90-mios.preset").read_text().splitlines())
        self.assertNotIn("mios-usb-allow-sync.timer", SSOT["user_units"])


if __name__ == "__main__":
    unittest.main()
