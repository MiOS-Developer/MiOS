#!/usr/bin/env python3
# AI-hint: task 1631 golden test: `miosd compliance-gate` disabled no-op, fixture-ARF verdict, datastream resolution, and the 86 / mios-oscap-gate shims.
import os, subprocess, tempfile, unittest, shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ARF = """<?xml version="1.0"?><arf:asset-report-collection xmlns:arf="a" xmlns:x="b">
<x:Benchmark><x:Rule id="r_hi" severity="high"/><x:Rule id="r_lo" severity="low"/></x:Benchmark>
<x:TestResult>
<x:rule-result idref="r_hi"><x:result>fail</x:result></x:rule-result>
<x:rule-result idref="r_lo"><x:result>fail</x:result></x:rule-result>
<x:rule-result idref="r_ok"><x:result>pass</x:result></x:rule-result>
</x:TestResult></arf:asset-report-collection>"""


def miosd():
    for c in (os.environ.get("MIOSD_BIN"),
              os.environ.get("CARGO_TARGET_DIR", "") + "/debug/miosd",
              "/var/tmp/mios-lane-x570-t1631/target/debug/miosd",
              str(ROOT / "src/mios-rs/target/debug/miosd")):
        if c and os.access(c, os.X_OK):
            return c
    return None


def gate(*args):
    p = subprocess.run([miosd(), "compliance-gate", *args], capture_output=True, text=True)
    return p.returncode, p.stdout.strip(), p.stderr


class T(unittest.TestCase):
    def setUp(self):
        self.d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.d, True)
        self.assertIsNotNone(miosd(), "build miosd (cargo build -p miosd) or set MIOSD_BIN")

    def toml(self, body):
        p = self.d / "mios.toml"
        p.write_text(body)
        return str(p)

    def test_disabled_noop(self):
        for body in ("", "[compliance]\nenabled = false\n", '[compliance]\nenabled = "true"\n'):
            rc, out, _ = gate("--toml", self.toml(body), "--oscap", "/nonexistent")
            self.assertEqual(rc, 0, body)

    def test_enabled_fail_closed(self):
        t = self.toml(f'[compliance]\nenabled = true\ndatastream = "{self.d}/missing.xml"\n')
        self.assertEqual(gate("--toml", t)[0], 2)
        ds = self.d / "ds.xml"; ds.write_text("<x/>")
        t = self.toml(f'[compliance]\nenabled = true\ndatastream = "{ds}"\nreport_path = "{self.d}/r"\n')
        self.assertEqual(gate("--toml", t, "--oscap", "/nonexistent")[0], 2)

    def test_arf_verdict(self):
        arf = self.d / "a.xml"; arf.write_text(ARF)
        self.assertEqual(gate("--arf", str(arf), "--severity", "high")[:2], (1, "1"))
        self.assertEqual(gate("--arf", str(arf), "--severity", "any")[:2], (1, "2"))
        low = self.d / "l.xml"; low.write_text(ARF.replace("r_hi", "zz").replace('"fail"', '"fail"').replace(
            '<x:Rule id="zz" severity="high"/>', ''))
        self.assertEqual(gate("--arf", str(low), "--severity", "medium")[:2], (0, "0"))
        bad = self.d / "b.xml"; bad.write_text("<a><b></a>")
        self.assertEqual(gate("--arf", str(bad))[0], 2)
        self.assertEqual(gate("--arf", str(self.d / "none.xml"))[0], 2)

    def test_full_run_with_stub_oscap_and_datastream_resolution(self):
        rep = self.d / "rep"
        osr = self.d / "os-release"; osr.write_text('ID="fedora"\n')
        ds = self.d / "ssg-fedora-ds.xml"; ds.write_text("<x/>")
        rpm = self.d / "rpm"; rpm.write_text(f"#!/bin/sh\necho /usr/share/other/ssg-rhel-ds.xml\necho {ds}\n"); rpm.chmod(0o755)
        osc = self.d / "oscap"
        osc.write_text(f'#!/bin/sh\necho "$@" > {self.d}/args\ncat > {rep}/oscap-results-arf.xml <<\'E\'\n{ARF}\nE\nexit 2\n')
        osc.chmod(0o755)
        t = self.toml(f'[compliance]\nenabled = true\nreport_path = "{rep}"\nseverity_gate = "high"\n')
        common = ("--toml", t, "--rpm", str(rpm), "--os-release", str(osr), "--oscap", str(osc))
        self.assertEqual(gate(*common, "--resolve-only")[:2], (0, str(ds)))
        rc, _, err = gate(*common)
        self.assertEqual(rc, 1, err)
        args = (self.d / "args").read_text()
        self.assertIn("xccdf eval --profile xccdf_org.ssgproject.content_profile_standard", args)
        self.assertTrue(args.strip().endswith(str(ds)))
        t2 = self.toml(f'[compliance]\nenabled = true\nreport_path = "{rep}"\nseverity_gate = "high"\n').replace("high", "high")
        osc.write_text(f'#!/bin/sh\nmkdir -p {rep}; echo "<a/>" > {rep}/oscap-results-arf.xml\nexit 0\n')
        self.assertEqual(gate(*common)[0], 0)
        osc.write_text("#!/bin/sh\nexit 4\n")
        self.assertEqual(gate(*common)[0], 2)

    def test_shims(self):
        s86 = (ROOT / "automation/86-oscap-compliance.sh").read_text()
        self.assertNotIn("python3", s86)
        self.assertNotIn("_toml_get", s86)
        self.assertIn("compliance-gate", s86)
        shim = ROOT / "usr/libexec/mios/mios-oscap-gate"
        self.assertNotIn("python", shim.read_text())
        arf = self.d / "a.xml"; arf.write_text(ARF)
        env = dict(os.environ, MIOSD_BIN=miosd())
        p = subprocess.run(["bash", str(shim), str(arf), "high"], env=env, capture_output=True, text=True)
        self.assertEqual((p.returncode, p.stdout.strip()), (1, "1"))
        p = subprocess.run(["bash", str(shim), str(self.d / "x")], env=env, capture_output=True, text=True)
        self.assertEqual(p.returncode, 2)


if __name__ == "__main__":
    unittest.main()
