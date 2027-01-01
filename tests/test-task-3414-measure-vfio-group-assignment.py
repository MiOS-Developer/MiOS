#!/usr/bin/env python3
# AI-hint: task 3414 - VFIO group preflight refuses partial assignment; display never implies compute.
import json, os, shutil, subprocess, sys, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VAL = os.path.join(ROOT, "usr", "libexec", "mios", "hw", "iommu_validator.py")
SSOT = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


def mkgroup(root, gid, fns):
    for bdf, cls in fns.items():
        d = os.path.join(root, gid, "devices", bdf)
        os.makedirs(d)
        open(os.path.join(d, "class"), "w").write(cls + "\n")


def run(root, assigned, tmp):
    plan = os.path.join(tmp, "plan.json")
    json.dump({"assigned": assigned}, open(plan, "w"))
    return subprocess.run([sys.executable, VAL, "--preflight", plan, "--sysfs-root", root, "--ssot", SSOT],
                          capture_output=True, text=True)


class T(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.root = os.path.join(self.tmp, "g")
        mkgroup(self.root, "1", {"0000:01:00.0": "0x030000", "0000:01:00.1": "0x040300",
                                 "0000:00:01.1": "0x060400"})
        mkgroup(self.root, "2", {"0000:02:00.0": "0x020000"})

    def test_ssot_keys(self):
        v = tomllib.load(open(SSOT, "rb"))["vfio"]
        self.assertTrue(v["preflight"]["refuse_partial_group"])
        self.assertFalse(v["measure"]["display_implies_compute"])
        self.assertEqual(v["measure"]["venus_role"], "graphics-transport-only")

    def test_full_group_ok_bridge_ignored(self):
        r = run(self.root, ["0000:01:00.0", "0000:01:00.1"], self.tmp)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_partial_group_rejected(self):
        r = run(self.root, ["0000:01:00.0"], self.tmp)
        self.assertEqual(r.returncode, 2)
        self.assertIn("The preflight rejects partial group assignment", r.stdout)
        self.assertIn("0000:01:00.1", r.stdout)

    def test_unknown_device_rejected(self):
        self.assertEqual(run(self.root, ["0000:09:00.0"], self.tmp).returncode, 2)

    def test_display_never_implies_compute(self):
        sys.path.insert(0, os.path.dirname(VAL))
        import iommu_validator as m
        c = m.capability(True, None, 3.2, "ivshmem", SSOT)
        self.assertTrue(c["display_available"])
        self.assertFalse(c["compute_available"])
        self.assertTrue(m.capability(False, True, ssot_path=SSOT)["compute_available"])


if __name__ == "__main__":
    unittest.main()
