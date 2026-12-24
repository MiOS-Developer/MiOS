#!/usr/bin/env python3
# AI-hint: Tests that the bootstrap repository's old MiOS-Xbox image scripts refuse before doing anything, and that MiOS-Provision.lib.ps1 takes its global preferences from the [windows.xbox] settings and refuses when a key is missing. The scan of all scripts for retired settings is conform.rs's no_shipped_script_carries_a_retired_setting.
# AI-related: tools/native/mios-install/src/xbox/conform.rs, usr/share/mios/mios.toml, /var/lib/mios-build/repos/mios-bootstrap-build/field/autounattend
"""Run: python3 -I tests/test-mios-xbox-legacy-retired.py -v   (pwsh optional: its tests skip without it)"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, ".."))

BS = os.environ.get("MIOS_BOOTSTRAP_TREE", "/var/lib/mios-build/repos/mios-bootstrap-build")
AU = os.path.join(BS, "field", "autounattend")
VENDOR = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")
PWSH = shutil.which("pwsh")
ENTRIES = ("New-MiOSISO.ps1", "Build-MiOSXboxISO.ps1", "Build-MiOSXbox.ps1", "Deploy-MiOSXbox.ps1",
           "Merge-MiOSPresets.ps1", "ConvertTo-MiOSPreset.ps1")


@unittest.skipUnless(os.path.isdir(AU), "bootstrap tree not present")
class TestBootstrapRefuses(unittest.TestCase):
    def test_entry_scripts_refuse_first(self):
        if not PWSH:
            self.skipTest("pwsh not installed")
        files = json.dumps([os.path.join(AU, f) for f in ENTRIES + ("New-MiOSAutounattend.ps1",)])
        ps = r'''
$out = @{}
foreach ($f in (ConvertFrom-Json $env:FILES)) {
  $t=$null;$e=$null; $ast=[System.Management.Automation.Language.Parser]::ParseFile($f,[ref]$t,[ref]$e)
  $first = $ast.EndBlock.Statements | Select-Object -First 1
  $out[[IO.Path]::GetFileName($f)] = @{ errors = $e.Count; first = $first.Extent.Text }
}
$out | ConvertTo-Json -Depth 3'''
        r = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", ps], capture_output=True, text=True,
                           timeout=300, env={**os.environ, "FILES": files})
        self.assertEqual(r.returncode, 0, r.stderr[-500:])
        res = json.loads(r.stdout)
        for f in ENTRIES:
            self.assertEqual(res[f]["errors"], 0)
            self.assertRegex(res[f]["first"], r"^throw 'MiOS-Xbox: .*retired.*build\.py", f)
        au = res["New-MiOSAutounattend.ps1"]["first"]
        self.assertRegex(au, r"^if \(\$SourceIso -or \$OutIso\) \{ throw 'MiOS-Xbox: .*retired")

    def test_entry_script_execution_refuses(self):
        if not PWSH:
            self.skipTest("pwsh not installed")
        r = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", os.path.join(AU, "Merge-MiOSPresets.ps1")],
                           capture_output=True, text=True, timeout=120)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("retired", r.stdout + r.stderr)

    def test_linux_iso_builder_refuses(self):
        r = subprocess.run(["bash", os.path.join(AU, "mios-build-iso.sh")], capture_output=True, text=True, timeout=60,
                           env={"PATH": "/usr/bin:/bin", "MIOS_ISO_WORKDIR": tempfile.gettempdir() + "/nonexistent-mios-iso"})
        self.assertEqual(r.returncode, 2)
        self.assertIn("retired", r.stderr)


@unittest.skipUnless(os.path.isdir(AU) and PWSH, "bootstrap tree or pwsh not present")
class TestBootstrapLibReadsSpec(unittest.TestCase):
    PS = r'''
$ErrorActionPreference = 'Stop'
. (Join-Path $env:AU 'MiOS-Provision.lib.ps1')
$toml = Read-MiosToml -Path $env:VENDOR -SingleFile
if ($env:EXTRA) { Merge-MiosTomlLayer -Dst $toml -Src (ConvertFrom-MiosTomlFile -Path $env:EXTRA) }
if ($env:DROP) { foreach ($k in ($env:DROP -split ',')) { [void]$toml.scalars.Remove($k) } }
try { (New-MiOSGlobalPrefCommands -Toml $toml) -join "`n" } catch { "ERROR: $($_.Exception.Message)" }
'''

    def run_lib(self, extra=None, drop=None):
        env = {**os.environ, "AU": AU, "VENDOR": VENDOR, "EXTRA": extra or "", "DROP": drop or "",
               "MIOS_BOOTSTRAP_BASE_TOML": "-"}
        r = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", self.PS], capture_output=True, text=True,
                           timeout=300, env=env)
        self.assertEqual(r.returncode, 0, r.stderr[-500:])
        return r.stdout

    def test_positive_spec_values(self):
        out = self.run_lib()
        self.assertNotIn("ERROR:", out)
        self.assertRegex(out, r'reg add "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced" /v TaskbarAl /t REG_DWORD /d 1 /f')
        self.assertRegex(out, r"/v SearchboxTaskbarMode /t REG_DWORD /d 0 /f")
        self.assertRegex(out, r"/v AllowPinnedFolderPersonalFolder /t REG_DWORD /d 1 /f")
        self.assertRegex(out, r"/v AllowPinnedFolderDownloads /t REG_DWORD /d 0 /f")
        self.assertRegex(out, r"/v AllowPinnedFolderDocuments /t REG_DWORD /d 0 /f")
        self.assertNotIn("Start_ShowDownloads", out)
        self.assertNotIn("/v TaskbarAl /t REG_DWORD /d 0", out)

    def test_negative_missing_spec_key_refuses(self):
        out = self.run_lib(drop="windows.xbox.preferences.taskbar_align")
        self.assertIn("ERROR: MiOS SSOT: spec key 'windows.xbox.preferences.taskbar_align' is missing", out)

    def test_follows_the_spec_not_a_hardcode(self):
        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as fh:
            fh.write("[windows.xbox.preferences]\nsearch_box_mode = 2\n")
        try:
            out = self.run_lib(extra=fh.name)
        finally:
            os.unlink(fh.name)
        self.assertRegex(out, r"/v SearchboxTaskbarMode /t REG_DWORD /d 2 /f")


if __name__ == "__main__":
    unittest.main()
