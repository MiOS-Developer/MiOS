#!/usr/bin/env python3
# AI-hint: Task 1973 -- the GPU detector units share one [unit_bases.gpu-detector]; units render byte-identical to the shipped files and a base key reaches all of them.
# AI-related: tools/native/mios-unit-gen/src/unit_base.rs, usr/share/mios/mios.toml [unit_bases.gpu-detector]
# Set MIOS_UNIT_GEN to a mios-unit-gen built from this tree to run the render cases.
import os, shutil, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
SYS = os.path.join(ROOT, "usr/lib/systemd/system")
UNITS = ["mios-gpu-amd", "mios-gpu-detect", "mios-gpu-intel", "mios-gpu-nvidia",
         "mios-gpu-pv-detect", "mios-gpu-status", "mios-cdi-detect"]
GEN = os.environ.get("MIOS_UNIT_GEN") or ""


def load():
    with open(TOML, "rb") as f:
        return tomllib.load(f)


def render(root, name):
    env = dict(os.environ, MIOS_ROOT=root)
    return subprocess.run([GEN, "--render", name], env=env, capture_output=True, text=True)


def scratch_root(text):
    d = tempfile.mkdtemp(prefix="mios-t1973-")
    os.makedirs(os.path.join(d, "usr/share/mios"))
    with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as f:
        f.write(text)
    return d


class Declared(unittest.TestCase):
    def test_all_seven_extend_one_base(self):
        doc = load()
        self.assertIn("gpu-detector", doc.get("unit_bases", {}))
        for u in UNITS:
            self.assertEqual(doc["units"][u + ".service"].get("extends"), "gpu-detector", u)

    def test_nvidia_dropin_is_declared(self):
        self.assertIn("mios-gpu-nvidia.service.d/10-cycle-fix.conf", load()["units"])

    def test_base_holds_the_shared_directives(self):
        svc = load()["unit_bases"]["gpu-detector"]["Service"]
        self.assertEqual((svc["Type"], svc["RemainAfterExit"]), ("oneshot", "yes"))

    def test_no_unit_repeats_what_the_base_owns(self):
        for u in UNITS:
            svc = load()["units"][u + ".service"]["Service"]
            self.assertEqual((svc["Type"], svc["RemainAfterExit"]), ("@base", "@base"), u)


@unittest.skipUnless(GEN and os.access(GEN, os.X_OK), "set MIOS_UNIT_GEN to a built mios-unit-gen")
class Rendered(unittest.TestCase):
    def test_byte_parity_with_shipped_units(self):
        for u in UNITS + ["mios-gpu-nvidia.service.d/10-cycle-fix.conf"]:
            name = u if u.endswith(".conf") else u + ".service"
            r = render(ROOT, name)
            self.assertEqual(r.returncode, 0, r.stderr)
            with open(os.path.join(SYS, name), newline="") as f:
                self.assertEqual(r.stdout, f.read(), name)

    def test_base_key_reaches_all_seven(self):
        text = open(TOML).read().replace(
            "RemainAfterExit = 'yes'\n\n[units.\"mios-gpu-amd.service\"]",
            "RemainAfterExit = 'yes'\nNoNewPrivileges = true\n\n[units.\"mios-gpu-amd.service\"]", 1)
        self.assertIn("NoNewPrivileges", text)
        d = scratch_root(text)
        try:
            for u in UNITS:
                self.assertIn("NoNewPrivileges=yes", render(d, u + ".service").stdout, u)
        finally:
            shutil.rmtree(d)

    def test_unknown_base_is_refused(self):
        d = scratch_root(open(TOML).read().replace('extends = "gpu-detector"', 'extends = "nope"', 1))
        try:
            r = render(d, "mios-gpu-amd.service")
            self.assertNotEqual(r.returncode, 0)
        finally:
            shutil.rmtree(d)

    def test_dangling_marker_is_refused(self):
        d = scratch_root(open(TOML).read().replace('extends = "gpu-detector"\n', "", 1))
        try:
            self.assertNotEqual(render(d, "mios-cdi-detect.service").returncode, 0)
        finally:
            shutil.rmtree(d)


if __name__ == "__main__":
    unittest.main()
