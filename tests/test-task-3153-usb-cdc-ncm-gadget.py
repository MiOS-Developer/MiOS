#!/usr/bin/env python3
# AI-hint: Task 3153 test: mios-tether-android classifies NCM vs RNDIS-only handsets from [edge.android_tether]; udev rule matches 4eeb/4eec only.
# AI-related: usr/libexec/mios/mios-tether-android, usr/lib/udev/rules.d/99-mios-ncm.rules, usr/share/mios/mios.toml
import os, re, subprocess, tempfile, tomllib, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SCRIPT = os.path.join(ROOT, "usr/libexec/mios/mios-tether-android")
RULES = os.path.join(ROOT, "usr/lib/udev/rules.d/99-mios-ncm.rules")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def table():
    with open(TOML, "rb") as f:
        return tomllib.load(f)["edge"]["android_tether"]


def fake_sysfs(root, vid, pid, iface="usb7"):
    dev = os.path.join(root, "devices/usb1/1-1")
    os.makedirs(os.path.join(dev, "1-1:1.0/net", iface))
    for n, v in (("idVendor", vid), ("idProduct", pid)):
        open(os.path.join(dev, n), "w").write(v + "\n")
    os.makedirs(os.path.join(root, "class/net"))
    os.symlink(os.path.join(dev, "1-1:1.0/net", iface), os.path.join(root, "class/net", iface))
    os.symlink(os.path.join(dev, "1-1:1.0"), os.path.join(dev, "1-1:1.0/net", iface, "device"))


def run(*args, sysfs=None):
    env = dict(os.environ, MIOS_TOML=TOML, MIOS_TOML_GET="/usr/bin/mios-toml-get", MIOS_IP="echo")
    if sysfs:
        env["MIOS_SYSFS"] = sysfs
    return subprocess.run(["bash", SCRIPT, *args], capture_output=True, text=True, env=env)


class TetherTest(unittest.TestCase):
    def test_dry_run_echoes_ssot(self):
        t = table(); r = run("status", "--dry-run")
        self.assertEqual(r.returncode, 0, r.stderr)
        for k in ("interface", "host_addr", "node_addr"):
            self.assertIn(t[k], r.stdout)

    def test_ncm_ok_and_setup(self):
        t = table(); vid, pid = t["ncm_product_ids"][1].split(":")
        with tempfile.TemporaryDirectory() as d:
            fake_sysfs(d, vid, pid)
            self.assertEqual(run("status", sysfs=d).returncode, 0)
            r = run("setup_host", "--dry-run", sysfs=d)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn(f"{t['host_addr']}/{t['prefix_len']}", r.stdout)
            self.assertIn(t["interface"], r.stdout)

    def test_rndis_only_is_degraded(self):
        vid, pid = table()["rndis_product_ids"][0].split(":")
        with tempfile.TemporaryDirectory() as d:
            fake_sysfs(d, vid, pid)
            r = run("status", sysfs=d)
            self.assertEqual(r.returncode, 2)
            self.assertIn("degraded", r.stdout)
            self.assertEqual(run("setup_host", sysfs=d).returncode, 2)

    def test_absent_and_usage(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "class/net"))
            self.assertEqual(run("status", sysfs=d).returncode, 1)
        self.assertEqual(run("bogus").returncode, 64)

    def test_no_literals_in_script(self):
        with open(SCRIPT) as f:
            src = f.read()
        self.assertIsNone(re.search(r"192\.168\.|usb0|4ee[0-9a-f]|\b\d+\.\d+\.\d+\.\d+\b", src))
        self.assertIsNone(re.search(r"\bpython(?:3)?\b", src), "network tooling reads SSOT through the native getter")

    def test_udev_rule(self):
        with open(RULES) as f:
            rule = f.read()
        body = "\n".join(l for l in rule.splitlines() if not l.startswith("#"))
        self.assertIn("4eeb", body); self.assertIn("4eec", body)
        self.assertNotIn("4ee3", rule)
        ids = {i.split(":")[1] for i in table()["ncm_product_ids"]}
        self.assertEqual(ids, set(re.search(r'idProduct\}=="([^"]+)"', body).group(1).split("|")))
        self.assertFalse(os.path.exists(os.path.join(ROOT, "etc/udev/rules.d/99-mios-ncm.rules")))

    def test_probe_adb_classifies_ncm_rndis_and_adb_only(self):
        with tempfile.TemporaryDirectory() as d:
            for tag, state_out, expect_rc, expect_text in (
                ("ncm", "Pixel 7 Pro\nncm,adb\nncm,adb\n", 0, "state=ok protocol=ncm"),
                ("rndis", "Pixel 7 Pro\nrndis,adb\nrndis,adb\n", 2, "state=degraded protocol=rndis"),
                ("adb", "Pixel 7 Pro\nadb\nadb\n", 1, "state=adb_only protocol=none"),
            ):
                fake_adb = os.path.join(d, f"fake-adb-{tag}")
                with open(fake_adb, "w") as f:
                    f.write(f"#!/bin/sh\nprintf '{state_out}'\n")
                os.chmod(fake_adb, 0o755)
                env = dict(os.environ, MIOS_ADB=f"sh {fake_adb}")
                r = subprocess.run(["bash", SCRIPT, "probe_adb", "TEST-SERIAL"], env=env, capture_output=True, text=True)
                self.assertEqual(r.returncode, expect_rc, r.stdout + r.stderr)
                self.assertIn(expect_text, r.stdout)
        r_missing = subprocess.run(["bash", SCRIPT, "probe_adb"], capture_output=True, text=True)
        self.assertEqual(r_missing.returncode, 64)


if __name__ == "__main__":
    unittest.main()
