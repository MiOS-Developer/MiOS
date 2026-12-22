#!/usr/bin/env python3
# AI-hint: ssh into the IDE container ([ide.ssh], off by default): the SSOT keys and their off defaults, the loopback user socket and its per-connection service, the sshd command line (keys only, no password, no PAM, nothing from /etc/ssh), a real key login through that command line run unprivileged over a pipe (the way the socket hands a connection to sshd -i), and the podman exec into the running IDE container. Runs as an ordinary user; starts no listener.
# AI-related: /usr/libexec/mios/mios-ide-ssh, /usr/lib/systemd/user/mios-ide-ssh.socket, /usr/lib/systemd/user/mios-ide-ssh@.service, /usr/share/mios/mios.toml
# AI-functions: IdeSsh

import importlib.machinery
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "usr/libexec/mios/mios-ide-ssh"
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_toml  # noqa: E402


def _load():
    loader = importlib.machinery.SourceFileLoader("mios_ide_ssh", str(SCRIPT))
    spec = importlib.util.spec_from_loader("mios_ide_ssh", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _tmp():
    # Programs may not run from /tmp under fapolicyd; sshd's StrictModes refuses a world-writable parent.
    base = os.environ.get("TMPDIR") if os.path.isdir(os.environ.get("TMPDIR", "")) and not os.environ["TMPDIR"].startswith("/tmp") else None
    return tempfile.mkdtemp(prefix="mios-ide-ssh-", dir=base or os.path.expanduser("~"))


class IdeSsh(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = _load()
        cls.vendor = mios_toml.vendor_tree(str(ROOT))

    def test_ssot(self):
        self.assertIs(self.vendor["ide"]["ssh"]["enabled"], False, "a new sign-in path ships off")
        self.assertRaises(ValueError, self.mod.settings, self.vendor)
        self.assertIs(self.vendor["tailscale"]["serve"]["routes"]["ide_ssh"]["enabled"], False, "not on the tailnet by default")
        on = mios_toml.vendor_tree(str(ROOT))
        on["ide"]["ssh"]["enabled"] = True
        cfg = self.mod.settings(on)
        self.assertEqual(cfg, {"state": "/var/lib/mios/ide/ssh", "sshd": "/usr/sbin/sshd", "container": "mios-ide"})
        self.assertIn("openssh-server", self.vendor["packages"]["critical"]["pkgs"], "the IDE image carries sshd")
        port = self.vendor["ports"]["ide_ssh"]
        self.assertIn("ide_ssh", self.vendor["ports"]["categories"]["devtools"]["members"])
        others = {k: v for k, v in self.vendor["ports"].items() if type(v) is int and k != "ide_ssh"}
        self.assertNotIn(port, others.values(), "a port of its own")
        on["ide"]["ssh"]["state_dir"] = "/var/lib/mios/elsewhere"
        self.assertRaises(ValueError, self.mod.settings, on)

    def test_units(self):
        sock = (ROOT / "usr/lib/systemd/user/mios-ide-ssh.socket").read_text()
        port = self.vendor["ports"]["ide_ssh"]
        self.assertIn(f"ListenStream=${{MIOS_NETWORK_LOOPBACK:-{self.vendor['network']['loopback']}}}:${{MIOS_PORTS_IDE_SSH:-{port}}}\n", sock,
                      "loopback only: the tailnet reaches it through [tailscale.serve.routes.ide_ssh]")
        self.assertIn("Accept=yes\n", sock)
        self.assertIn("ConditionUser=1000\n", sock)
        svc = (ROOT / "usr/lib/systemd/user/mios-ide-ssh@.service").read_text()
        for line in ("ExecStart=/usr/bin/python3 /usr/libexec/mios/mios-ide-ssh serve\n", "StandardInput=socket\n", "StandardOutput=socket\n"):
            self.assertIn(line, svc)
        self.assertIn("disable mios-ide-ssh.socket\n", (ROOT / "usr/lib/systemd/user-preset/90-mios.preset").read_text())
        self.assertIs(self.vendor["units"]["mios-ide-ssh.socket"]["enable"], False)

    def test_sshd_takes_keys_only_and_nothing_from_etc(self):
        argv = self.mod.sshd_argv("/usr/sbin/sshd", "/s")
        self.assertEqual(argv[:5], ["/usr/sbin/sshd", "-i", "-e", "-f", "/dev/null"])
        opts = dict(a.split("=", 1) for a in argv[6::2])
        self.assertEqual({k: opts[k] for k in ("AuthenticationMethods", "PasswordAuthentication", "KbdInteractiveAuthentication", "UsePAM",
                                               "PermitRootLogin", "HostKey", "AuthorizedKeysFile", "GatewayPorts", "PermitTunnel")},
                         {"AuthenticationMethods": "publickey", "PasswordAuthentication": "no", "KbdInteractiveAuthentication": "no",
                          "UsePAM": "no", "PermitRootLogin": "no", "HostKey": "/s/host_ed25519", "AuthorizedKeysFile": "/s/authorized_keys",
                          "GatewayPorts": "no", "PermitTunnel": "no"})
        self.assertNotIn("StrictModes", opts)

    @unittest.skipUnless(os.access("/usr/sbin/sshd", os.X_OK) and shutil.which("ssh") and shutil.which("ssh-keygen"), "no OpenSSH here")
    def test_a_key_signs_in_and_nothing_else_does(self):
        self.assertNotEqual(os.geteuid(), 0, "runs as an ordinary user")
        tmp = _tmp()
        try:
            os.chmod(tmp, 0o700)
            home, state = os.path.join(tmp, "home"), os.path.join(tmp, "state")
            os.makedirs(os.path.join(home, ".ssh"), mode=0o700)
            keys = {}
            for name in ("mine", "other"):
                path = os.path.join(tmp, name)
                subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", name, "-f", path], check=True)
                keys[name] = path
            shutil.copy(keys["mine"] + ".pub", os.path.join(home, ".ssh", "authorized_keys"))
            self.mod.prepare(state, home)
            self.assertEqual(oct(os.stat(state).st_mode & 0o777), "0o700")
            self.assertEqual(oct(os.stat(os.path.join(state, "authorized_keys")).st_mode & 0o777), "0o600")
            hostkey = Path(state, "host_ed25519").read_bytes()
            self.mod.prepare(state, home)
            self.assertEqual(Path(state, "host_ed25519").read_bytes(), hostkey, "the host key is made once")
            proxy = " ".join("'" + a.replace("'", "'\\''") + "'" for a in self.mod.sshd_argv("/usr/sbin/sshd", state))

            def ssh(*extra):
                return subprocess.run(["ssh", "-F", "/dev/null", "-o", "BatchMode=yes", "-o", f"UserKnownHostsFile={tmp}/kh",
                                       "-o", "StrictHostKeyChecking=accept-new", "-o", f"ProxyCommand={proxy}", *extra,
                                       "ide", "echo signed-in"], capture_output=True, text=True, timeout=30)
            done = ssh("-o", "IdentitiesOnly=yes", "-i", keys["mine"])
            self.assertEqual(done.stdout.strip(), "signed-in", done.stderr)
            self.assertNotIn("signed-in", ssh("-o", "IdentitiesOnly=yes", "-i", keys["other"]).stdout, "a key the host does not take")
            self.assertNotIn("signed-in", ssh("-o", "PreferredAuthentications=password,keyboard-interactive").stdout, "no password")
            os.unlink(os.path.join(home, ".ssh", "authorized_keys"))
            self.mod.prepare(state, home)
            self.assertNotIn("signed-in", ssh("-o", "IdentitiesOnly=yes", "-i", keys["mine"]).stdout, "a key removed on the host counts at once")
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    def test_a_connection_runs_sshd_inside_the_running_ide_container(self):
        tmp = _tmp()
        try:
            log, stub = os.path.join(tmp, "log"), os.path.join(tmp, "podman")
            Path(stub).write_text('#!/bin/sh\nprintf "%s\\n" "$*" >>"$LOG"\n[ "$1" = container ] && echo "$RUNNING"\nexit 0\n')
            os.chmod(stub, 0o755)
            code = ("import importlib.machinery,importlib.util,sys\n"
                    f"l=importlib.machinery.SourceFileLoader('m',{str(SCRIPT)!r});s=importlib.util.spec_from_loader('m',l)\n"
                    "m=importlib.util.module_from_spec(s);l.exec_module(m)\n"
                    f"m.PODMAN={stub!r};m.prepare=lambda state,home:None\n"
                    "sys.exit(m.serve({'state':'/var/lib/mios/ide/ssh','sshd':'/usr/sbin/sshd','container':'mios-ide'}))\n")
            for running, rc in (("false", 69), ("true", 0)):
                Path(log).write_text("")
                done = subprocess.run([sys.executable, "-c", code], env={**os.environ, "LOG": log, "RUNNING": running},
                                      capture_output=True, text=True, timeout=10)
                if not os.access(stub, os.X_OK) or "Permission denied" in done.stderr:
                    self.skipTest("this folder may not run programs")
                self.assertEqual(done.returncode, rc, done.stderr)
                calls = Path(log).read_text().splitlines()
                self.assertEqual(calls[0], "container inspect --format {{.State.Running}} mios-ide")
                if running == "true":
                    self.assertEqual(calls[1], "exec -i mios-ide " + " ".join(self.mod.sshd_argv("/usr/sbin/sshd", "/var/lib/mios/ide/ssh")))
                else:
                    self.assertEqual(len(calls), 1, "no sshd while the IDE is not running")
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
