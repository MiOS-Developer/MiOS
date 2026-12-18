#!/usr/bin/env python3
"""Task 1965: mios-unit-gen bakes a deny-by-default sandbox into long-running services."""
import os, pathlib, re, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-unit-gen"
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t1965/target")
TC = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
BASE = ["NoNewPrivileges=yes", "ProtectSystem=strict", "ProtectHome=yes", "PrivateTmp=yes",
        "SystemCallFilter=@system-service", "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6",
        "CapabilityBoundingSet="]
BLOCK = "[security.sandbox_baseline]\n"


def binary():
    env = dict(os.environ, CARGO_TARGET_DIR=TARGET, CARGO_BUILD_JOBS="4",
               PATH=TC + os.pathsep + os.environ["PATH"])
    subprocess.run(["cargo", "build", "-q", "--manifest-path", str(CRATE / "Cargo.toml")],
                   check=True, env=env)
    return pathlib.Path(TARGET) / "debug/mios-unit-gen"


def ssot_baseline():
    t = (ROOT / "usr/share/mios/mios.toml").read_text()
    m = re.search(r"^\[security\.sandbox_baseline\]\n(?:(?!\[).*\n)*", t, re.M)
    return m.group(0) if m else ""


def render(exe, toml, name):
    with tempfile.TemporaryDirectory(dir="/var/tmp") as d:
        p = pathlib.Path(d)
        (p / "usr/share/mios").mkdir(parents=True)
        (p / "usr/share/mios/mios.toml").write_text(toml)
        subprocess.run([str(exe), "--write", "--root", str(p)], check=True,
                       env=dict(os.environ, MIOS_ROOT=str(p)), capture_output=True)
        f = p / "usr/lib/systemd/system" / name
        return f.read_text() if f.exists() else None


def unit(name, extra="", svc='Type = "simple"\nExecStart = "/usr/bin/x"\n'):
    return f'[units."{name}".Service]\n{svc}\n{extra}'


class Sandbox(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.exe = binary()
        cls.on = ssot_baseline().replace("enabled = false", "enabled = true")

    def r(self, body, head=None, name="a.service"):
        return render(self.exe, (self.on if head is None else head) + "\n" + body, name)

    def test_ssot_declares_baseline_disabled_by_default(self):
        b = ssot_baseline()
        self.assertIn("enabled = false", b)
        for line in BASE:
            self.assertIn(f'"{line}"', b)

    def test_minimal_service_gets_every_baseline_key(self):
        out = self.r(unit("a.service"))
        for line in BASE:
            self.assertIn(line + "\n", out)

    def test_override_relaxes_exactly_one_key(self):
        out = self.r(unit("a.service", '[units."a.service".Service.sandbox]\nProtectHome = ""\nReadWritePaths = "/etc/mios /var/lib/mios"\n'))
        self.assertNotIn("ProtectHome", out)
        self.assertIn("ReadWritePaths=/etc/mios /var/lib/mios\n", out)
        for line in BASE:
            if not line.startswith("ProtectHome"):
                self.assertIn(line + "\n", out)

    def test_override_replaces_value(self):
        out = self.r(unit("a.service", '[units."a.service".Service.sandbox]\nNoNewPrivileges = "no"\nCapabilityBoundingSet = "CAP_NET_BIND_SERVICE"\n'))
        self.assertIn("NoNewPrivileges=no\n", out)
        self.assertNotIn("NoNewPrivileges=yes", out)
        self.assertIn("CapabilityBoundingSet=CAP_NET_BIND_SERVICE\n", out)

    def test_disabled_oneshot_unconfined_and_dropin_are_untouched(self):
        self.assertNotIn("NoNewPrivileges", self.r(unit("a.service"), head=ssot_baseline()))
        self.assertNotIn("NoNewPrivileges", self.r(unit("a.service", svc='Type = "oneshot"\nExecStart = "/x"\n')))
        roster = '[security.privileged_units]\nunconfined = ["a.service"]\n'
        self.assertNotIn("NoNewPrivileges", self.r(unit("a.service"), head=roster + self.on))
        self.assertNotIn("NoNewPrivileges", self.r(unit("a.service.d/10.conf"), name="a.service.d/10.conf"))

    def test_declared_key_wins(self):
        out = self.r(unit("a.service", svc='ExecStart = "/x"\nProtectSystem = "full"\n'))
        self.assertIn("ProtectSystem=full\n", out)
        self.assertEqual(out.count("ProtectSystem"), 1)

    def test_hermes_worker_renders_byte_identical_with_baseline_on(self):
        text = (ROOT / "usr/share/mios/mios.toml").read_text()
        on = text.replace(BLOCK + "enabled = false", BLOCK + "enabled = true")
        self.assertNotEqual(on, text)
        off = render(self.exe, text, "hermes-worker.service")
        self.assertTrue(off)
        self.assertEqual(off, render(self.exe, on, "hermes-worker.service"))


if __name__ == "__main__":
    unittest.main()
