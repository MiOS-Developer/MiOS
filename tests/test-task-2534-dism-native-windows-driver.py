#!/usr/bin/env python3
# AI-hint: Task 2534 - Export-MiOSDrivers.ps1 stages only curated NIC/storage INFs and plans DISM /Add-Driver /Recurse.
# AI-related: tools/windows/Export-MiOSDrivers.ps1, usr/share/mios/mios.toml
"""Static contract checks plus a pwsh -PlanOnly run (skipped when pwsh is absent)."""
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
PS1 = os.path.join(ROOT, "tools", "windows", "Export-MiOSDrivers.ps1")
TOML = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


def read(p):
    with open(p, encoding="utf-8") as f:
        return f.read()


class DriverPackContract(unittest.TestCase):
    def test_toml_section_curates_three_vendors(self):
        t = read(TOML)
        self.assertIn("[windows.driver_pack]", t)
        sec = t.split("[windows.driver_pack.vendor_ids]", 1)[1].split("\n[", 1)[0]
        for name, vid in (("Intel", "8086"), ("Realtek", "10EC"), ("MediaTek", "14C3")):
            self.assertRegex(sec, rf'{name}\s*=\s*"{vid}"')

    def test_script_is_not_the_stub(self):
        s = read(PS1)
        self.assertNotIn("GENERATED - DO NOT EDIT", s)
        self.assertIn("/Add-Driver", s)
        self.assertIn("/Recurse", s)
        self.assertIn("windows.driver_pack", s)

    @unittest.skipUnless(shutil.which("pwsh"), "pwsh not installed")
    def test_plan_stages_only_curated_inf_and_plans_dism(self):
        with tempfile.TemporaryDirectory() as d:
            for name, cls, ven in (("intel", "Net", "8086"), ("nv", "Net", "10DE"), ("gfx", "Display", "8086")):
                os.makedirs(os.path.join(d, "src", name))
                with open(os.path.join(d, "src", name, "x.inf"), "w") as f:
                    f.write(f"[Version]\nClass = {cls}\n[M]\n%a%=I,PCI\\VEN_{ven}&DEV_1\n")
            out = os.path.join(d, "out")
            r = subprocess.run(["pwsh", "-NoProfile", "-File", PS1, "-Config", TOML, "-Source", os.path.join(d, "src"),
                                "-Destination", out, "-Wim", "install.wim", "-PlanOnly"],
                               capture_output=True, text=True, timeout=120)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(sorted(os.listdir(out)), ["driver-paths.unattend.xml", "intel"])  # negatives: wrong vendor, wrong class
            self.assertRegex(r.stdout, r"/Add-Driver /Driver:\S+ /Recurse")
            self.assertTrue(re.search(r"/Unmount-Image .*?/Commit", r.stdout))

    @unittest.skipUnless(shutil.which("pwsh"), "pwsh not installed")
    def test_missing_config_fails(self):
        r = subprocess.run(["pwsh", "-NoProfile", "-File", PS1, "-Config", "/nonexistent.toml"],
                           capture_output=True, text=True, timeout=120)
        self.assertNotEqual(r.returncode, 0)


class UnattendOfflineNetwork(unittest.TestCase):
    """autounattend must skip the OOBE network requirement and carry the driver path (offline install)."""

    def _xml(self, **kw):
        import sys
        sys.path.insert(0, os.path.join(ROOT, "usr", "libexec", "mios", "win"))
        import unattend_gen
        cfg = unattend_gen.UnattendConfig(preset=unattend_gen.Preset.MINIMAL, username="operator",
                                          password="fixture-pass-1", **kw)
        return unattend_gen.UnattendGenerator(cfg, mock=True).generate_xml_string()

    def test_bypassnro_and_driverpaths_by_default(self):
        x = self._xml()
        self.assertIn("BypassNRO", x)
        self.assertIn("HideWirelessSetupInOOBE", x)
        self.assertIn("DriverPaths", x)

    def test_bypassnro_can_be_disabled(self):
        self.assertNotIn("BypassNRO", self._xml(bypass_nro=False))

    def test_no_driver_path_omits_driverpaths(self):
        self.assertNotIn("DriverPaths", self._xml(driver_path=""))


if __name__ == "__main__":
    unittest.main()
