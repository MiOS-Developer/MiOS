#!/usr/bin/env python3
# AI-hint: What a machine needs to work straight from the repository, where the first machines were set up by hand: graphics card names, container privileges and settings.
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-gpu-roles
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import tomllib
import unittest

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
    """mios-usbguard --sync-peers: a device the owner allowed on one machine is allowed on all."""

    PEER_RULES = '''1: allow with-interface match-all { 03:*:* }
2: allow id 1d6b:0002 serial "0000:0e:00.0" name "xHCI Host Controller" with-interface 09:00:00
3: allow id 1111:0001 serial "a { ff:00:00 }" name "Audio" hash "xx" via-port "1-7" with-interface { 01:01:20 03:00:00 }
4: allow id 1111:0002 with-interface 03:01:01
5: allow id 1111:0003
6: block id 1111:0004
7: allow id 1111:0005 with-interface { 08:06:50 03:01:01 }'''

    def sync(self, own_rules="", peer=None):
        with tempfile.TemporaryDirectory() as tmp:
            peer = dict({"Online": True, "OS": "linux", "UserID": 7, "DNSName": "mios-b.example.ts.net."}, **(peer or {}))
            files = {"status": json.dumps({"Self": {"UserID": 7}, "Peer": {"x": peer}}), "own": own_rules, "peer": self.PEER_RULES}
            for name, text in files.items():
                (pathlib.Path(tmp) / name).write_text(text + "\n")
            stubs = {"tailscale": f"cat {tmp}/status", "mios-toml-get": "echo 8100", "ssh": f"cat {tmp}/peer",
                     "usbguard": f'if [ "$1" = list-rules ]; then cat {tmp}/own; else echo "$2" >> {tmp}/added; fi'}
            for name, body in stubs.items():
                (pathlib.Path(tmp) / name).write_text("#!/bin/sh\n" + body + "\n")
                (pathlib.Path(tmp) / name).chmod(0o755)
            run = subprocess.run(["python3", str(ROOT / "usr/libexec/mios/mios-usbguard"), "--sync-peers"],
                                 env=dict(os.environ, PATH=f"{tmp}:/usr/bin:/bin"), capture_output=True, text=True, timeout=60)
            self.assertEqual(run.returncode, 0, run.stderr)
            added = pathlib.Path(tmp) / "added"
            return added.read_text().splitlines() if added.exists() else []

    def test_approvals_of_another_machine_are_taken_over(self):
        self.assertEqual(self.sync(), ["allow id 1111:0001 with-interface match-all { 01:*:* 03:*:* }", "allow id 1111:0003",
                                       "allow id 1111:0005 with-interface match-all { 03:*:* 08:*:* }"])

    def test_nothing_is_added_twice_and_a_local_block_wins(self):
        own = "1: allow id 1111:0001 with-interface match-all { 01:*:* 03:*:* }\n2: block id 1111:0003\n3: allow id 1111:0005"
        self.assertEqual(self.sync(own), [])

    def test_only_the_owners_own_machines_count(self):
        for other in ({"UserID": 8}, {"Tags": ["tag:shared"]}, {"Online": False}, {"OS": "windows"}):
            self.assertEqual(self.sync(peer=other), [], other)

    def test_every_login_runs_it(self):
        self.assertIn("--sync-peers", SSOT["user_units"]["mios-usb-allow-sync.service"]["Service"]["ExecStart"])
        self.assertIn("enable mios-usb-allow-sync.timer", (ROOT / "usr/lib/systemd/user-preset/90-mios.preset").read_text().splitlines())


if __name__ == "__main__":
    unittest.main()
