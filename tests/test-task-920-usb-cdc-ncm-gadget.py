#!/usr/bin/env python3
"""Task 920: Android CDC-NCM tether: SSOT table, udev rule, status/setup_host verbs."""
import json, os, re, stat, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "usr/libexec/mios/mios-tether-android")
RULE = os.path.join(ROOT, "usr/lib/udev/rules.d/99-mios-ncm.rules")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def table():
    with open(TOML, "rb") as f:
        return tomllib.load(f)["edge"]["android_tether"]


class Tether(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.sys = os.path.join(self.tmp.name, "sys")
        self.bin = os.path.join(self.tmp.name, "bin")
        self.log = os.path.join(self.tmp.name, "ip.log")
        os.makedirs(self.bin)
        ip = os.path.join(self.bin, "ip")
        open(ip, "w").write('#!/bin/sh\necho "$@" >> "%s"\n' % self.log)
        os.chmod(ip, 0o755)

    def tearDown(self):
        self.tmp.cleanup()

    def plug(self, pid, netdev=True):
        d = os.path.join(self.sys, "bus/usb/devices/1-1")
        os.makedirs(d, exist_ok=True)
        open(d + "/idVendor", "w").write(table()["vendor_id"] + "\n")
        open(d + "/idProduct", "w").write(pid + "\n")
        if netdev:
            os.makedirs(os.path.join(self.sys, "class/net", table()["interface"]), exist_ok=True)

    def run_verb(self, verb):
        env = dict(os.environ, MIOS_TOML=TOML, MIOS_SYSFS_ROOT=self.sys,
                   PATH=self.bin + ":" + os.environ["PATH"])
        p = subprocess.run(["python3", SCRIPT, verb], env=env, capture_output=True, text=True)
        return p.returncode, (json.loads(p.stdout) if p.stdout.strip() else {}), p.stderr

    def test_ssot_table_and_rule_agree(self):
        t = table()
        self.assertNotIn("4ee3", [x.lower() for x in t["ncm_product_ids"]])
        rule = open(RULE).read()
        m = re.search(r'ATTRS\{idProduct\}=="([^"]+)"', rule)
        self.assertEqual(sorted(m.group(1).split("|")), sorted(t["ncm_product_ids"]))
        self.assertIn('NAME="%s"' % t["interface"], rule)
        self.assertNotIn("4ee3", re.sub(r"^#.*$", "", rule, flags=re.M))

    def test_script_has_no_literals(self):
        src = open(SCRIPT).read()
        t = table()
        for lit in [t["vendor_id"], t["interface"], t["host_address"].split("/")[0], *t["ncm_product_ids"], "4ee3"]:
            self.assertNotIn(lit, re.sub(r"^#.*$", "", src, flags=re.M), lit)
        self.assertTrue(os.stat(SCRIPT).st_mode & stat.S_IXUSR)

    def test_ncm_attach_assigns_ssot_address(self):
        for pid in table()["ncm_product_ids"]:
            self.plug(pid)
            code, r, _ = self.run_verb("setup_host")
            self.assertEqual((code, r["state"], r["function"]), (0, "ok", "ncm"))
        log = open(self.log).read()
        self.assertIn("addr replace %s dev %s" % (table()["host_address"], table()["interface"]), log)
        self.assertIn("link set %s up" % table()["interface"], log)

    def test_rndis_is_degraded_and_unconfigured(self):
        self.plug("4ee3")
        code, r, _ = self.run_verb("status")
        self.assertEqual((code, r["state"], r["function"]), (4, "absent", "rndis"))  # not preferred
        self.assertIn("RNDIS", r["reason"])
        # preference allows rndis: degraded report, exit 3
        toml = os.path.join(self.tmp.name, "m.toml")
        open(toml, "w").write(open(TOML).read().replace('protocol_preference = ["ncm"]', 'protocol_preference = ["ncm", "rndis"]'))
        env = dict(os.environ, MIOS_TOML=toml, MIOS_SYSFS_ROOT=self.sys, PATH=self.bin + ":" + os.environ["PATH"])
        p = subprocess.run(["python3", SCRIPT, "status"], env=env, capture_output=True, text=True)
        self.assertEqual((p.returncode, json.loads(p.stdout)["state"]), (3, "degraded"))
        self.assertFalse(os.path.exists(self.log))

    def test_absent_and_missing_config(self):
        code, r, _ = self.run_verb("setup_host")
        self.assertEqual((code, r["state"]), (4, "absent"))
        self.assertFalse(os.path.exists(self.log))
        env = dict(os.environ, MIOS_TOML="/nonexistent", MIOS_SYSFS_ROOT=self.sys)
        p = subprocess.run(["python3", SCRIPT, "status"], env=env, capture_output=True, text=True)
        self.assertNotEqual(p.returncode, 0)
        self.assertNotEqual(self.run_verb("bogus")[0], 0)


if __name__ == "__main__":
    unittest.main()
