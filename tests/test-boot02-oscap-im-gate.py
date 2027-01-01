#!/usr/bin/env python3
# AI-hint: Two-sided unit tests for BOOT-02 OpenSCAP / oscap-im build gate, SSOT [compliance].oscap_skip_rules tailoring, XXE rejection, offline deferral, and Containerfile zero-hardcode contract.
# AI-related: automation/lib/oscap-im-gate.py, Containerfile, usr/share/mios/mios.toml [compliance]
"""Unit tests for BOOT-02 OpenSCAP / oscap-im build gate."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
GATE = ROOT / "automation/lib/oscap-im-gate.py"
CONTAINERFILE = ROOT / "Containerfile"
MIOS_TOML = ROOT / "usr/share/mios/mios.toml"

spec = importlib.util.spec_from_file_location("oscap_im_gate", GATE)
assert spec and spec.loader
mod = importlib.util.module_from_spec(spec)
sys.modules["oscap_im_gate"] = mod
spec.loader.exec_module(mod)


SAMPLE_ARF = """<?xml version="1.0" encoding="UTF-8"?>
<arf:asset-report-collection xmlns:arf="http://scap.nist.gov/schema/asset-reporting-format/1.1"
                             xmlns:xccdf="http://checklists.nist.gov/xccdf/1.2">
  <xccdf:Benchmark>
    <xccdf:Rule id="xccdf_org.ssgproject.content_rule_crit" severity="critical"/>
    <xccdf:Rule id="xccdf_org.ssgproject.content_rule_high" severity="high"/>
    <xccdf:Rule id="xccdf_org.ssgproject.content_rule_med" severity="medium"/>
    <xccdf:Rule id="xccdf_org.ssgproject.content_rule_low" severity="low"/>
  </xccdf:Benchmark>
  <xccdf:TestResult>
    <xccdf:rule-result idref="xccdf_org.ssgproject.content_rule_crit"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
    <xccdf:rule-result idref="xccdf_org.ssgproject.content_rule_high"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
    <xccdf:rule-result idref="xccdf_org.ssgproject.content_rule_med"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
    <xccdf:rule-result idref="xccdf_org.ssgproject.content_rule_low"><xccdf:result>pass</xccdf:result></xccdf:rule-result>
  </xccdf:TestResult>
</arf:asset-report-collection>
"""


def _run_cli(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([sys.executable, str(GATE), *args], capture_output=True, text=True)


class Boot02OscapImGateTests(unittest.TestCase):
    def test_shipped_ssot_compliance_defaults_and_containerfile_no_hardcode(self):
        cfg = mod.load_config(MIOS_TOML)
        self.assertFalse(cfg.enabled)
        self.assertEqual(cfg.severity_gate, "high")
        self.assertFalse(cfg.remediate)
        self.assertFalse(cfg.fetch_remote_resources)
        self.assertEqual(cfg.oscap_skip_rules, ())

        cf = CONTAINERFILE.read_text(encoding="utf-8")
        self.assertIn("ARG MIOS_COMPLIANCE_OFFLINE=1", cf)
        self.assertIn("automation/lib/oscap-im-gate.py", cf)
        self.assertNotIn("xccdf_org.ssgproject.content_rule_", cf)
        self.assertNotIn("--skip-rule", cf)

    def test_severity_thresholds_and_skip_rules_suppression(self):
        self.assertEqual(mod.evaluate_arf(SAMPLE_ARF, "high"), (2, 3, 0))
        self.assertEqual(mod.evaluate_arf(SAMPLE_ARF, "critical"), (2, 3, 0))
        self.assertEqual(mod.evaluate_arf(SAMPLE_ARF, "medium"), (3, 3, 0))
        self.assertEqual(
            mod.evaluate_arf(SAMPLE_ARF, "high", ("xccdf_org.ssgproject.content_rule_high",)),
            (1, 3, 1),
        )
        self.assertEqual(
            mod.evaluate_arf(
                SAMPLE_ARF,
                "high",
                ("xccdf_org.ssgproject.content_rule_high", "xccdf_org.ssgproject.content_rule_crit"),
            ),
            (0, 3, 2),
        )

    def test_tailoring_xml_and_unsafe_rule_rejection(self):
        xml = mod.build_tailoring_xml("standard", ("xccdf_org.ssgproject.content_rule_high",))
        self.assertIn('extends="xccdf_org.ssgproject.content_profile_standard"', xml)
        self.assertIn('idref="xccdf_org.ssgproject.content_rule_high" selected="false"', xml)
        with tempfile.TemporaryDirectory() as td:
            bad = Path(td) / "bad.toml"
            bad.write_text('[compliance]\nenabled = true\noscap_skip_rules = ["bad\"id"]\n', encoding="utf-8")
            with self.assertRaises(mod.GateError):
                mod.load_config(bad)

    def test_xxe_and_malformed_xml_fail_closed(self):
        with self.assertRaises(mod.GateError):
            mod.evaluate_arf('<!DOCTYPE foo [<!ENTITY x "y">]><a/>', "high")
        with self.assertRaises(mod.GateError):
            mod.evaluate_arf("<a><b></a>", "high")

    def test_disabled_noop_and_offline_missing_scap_behavior(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            off = root / "off.toml"
            off.write_text("[compliance]\nenabled = false\n", encoding="utf-8")
            self.assertEqual(_run_cli("--toml", str(off), "--root", str(root)).returncode, 0)

            on = root / "on.toml"
            on.write_text('[compliance]\nenabled = true\ndatastream = "missing-ds.xml"\n', encoding="utf-8")
            strict = _run_cli("--toml", str(on), "--root", str(root), "--scanner-bin", "/nonexistent/oscap")
            self.assertEqual(strict.returncode, 2)
            offline = _run_cli(
                "--toml", str(on), "--root", str(root), "--scanner-bin", "/nonexistent/oscap", "--allow-missing-scap"
            )
            self.assertEqual(offline.returncode, 0)
            self.assertIn("deferred", offline.stderr)

    def test_stubbed_scan_enforces_high_fail_and_ssot_skip(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            ds = root / "ssg-fedora-ds.xml"
            ds.write_text("<ds/>", encoding="utf-8")
            report_dir = root / "out"
            log = root / "args.txt"
            stub = root / "stub-oscap"
            stub.write_text(
                f"""#!/usr/bin/env python3
import pathlib, sys
args = sys.argv[1:]
pathlib.Path({str(log)!r}).write_text("\\n".join(args), encoding="utf-8")
arf = args[args.index("--results-arf") + 1]
pathlib.Path(arf).write_text({SAMPLE_ARF!r}, encoding="utf-8")
raise SystemExit(2)
""",
                encoding="utf-8",
            )
            stub.chmod(stub.stat().st_mode | stat.S_IXUSR)

            toml_fail = root / "fail.toml"
            toml_fail.write_text(
                f'[compliance]\nenabled = true\ndatastream = "{ds}"\nseverity_gate = "high"\n',
                encoding="utf-8",
            )
            r_fail = _run_cli(
                "--toml", str(toml_fail), "--root", str(root), "--scanner-bin", str(stub), "--report-dir", str(report_dir)
            )
            self.assertEqual(r_fail.returncode, 1)
            self.assertEqual(r_fail.stdout.strip(), "2")
            self.assertNotIn("--tailoring-file", log.read_text(encoding="utf-8"))

            toml_skip = root / "skip.toml"
            toml_skip.write_text(
                f'[compliance]\nenabled = true\ndatastream = "{ds}"\nseverity_gate = "high"\n'
                'oscap_skip_rules = ["xccdf_org.ssgproject.content_rule_crit", "xccdf_org.ssgproject.content_rule_high"]\n',
                encoding="utf-8",
            )
            r_pass = _run_cli(
                "--toml", str(toml_skip), "--root", str(root), "--scanner-bin", str(stub), "--report-dir", str(report_dir)
            )
            self.assertEqual(r_pass.returncode, 0, r_pass.stderr)
            self.assertEqual(r_pass.stdout.strip(), "0")
            recorded = log.read_text(encoding="utf-8")
            self.assertIn("--tailoring-file", recorded)
            self.assertIn("xccdf_org.mios.tailored_profile_standard", recorded)
            self.assertIn("xccdf", recorded)

            # Opt-in remediate=true uses oscap-im CLI shape (no 'xccdf eval' subcommand).
            toml_rem = root / "rem.toml"
            toml_rem.write_text(
                f'[compliance]\nenabled = true\nremediate = true\ndatastream = "{ds}"\n',
                encoding="utf-8",
            )
            r_rem = _run_cli(
                "--toml", str(toml_rem), "--root", str(root), "--scanner-bin", str(stub), "--report-dir", str(report_dir)
            )
            self.assertEqual(r_rem.returncode, 1)
            self.assertNotIn("eval", log.read_text(encoding="utf-8").splitlines())

            # Tool error (exit 4) fails closed with exit 2.
            bad_stub = root / "bad-oscap"
            bad_stub.write_text("#!/bin/sh\nexit 4\n", encoding="utf-8")
            bad_stub.chmod(bad_stub.stat().st_mode | stat.S_IXUSR)
            r_err = _run_cli(
                "--toml", str(toml_fail), "--root", str(root), "--scanner-bin", str(bad_stub), "--report-dir", str(report_dir)
            )
            self.assertEqual(r_err.returncode, 2)


    def test_resolve_datastream_falls_back_to_id_like(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "etc").mkdir()
            (root / "etc/os-release").write_text('ID=mios\nID_LIKE="fedora"\n', encoding="utf-8")
            ds_dir = root / "usr/share/xml/scap/ssg/content"
            ds_dir.mkdir(parents=True)
            ds = ds_dir / "ssg-fedora-ds.xml"
            ds.write_text("<ds/>", encoding="utf-8")
            cfg = mod.ComplianceConfig(True, "standard", "", "high", False, False, "/usr/share/mios/compliance", ())
            self.assertEqual(mod.resolve_datastream(cfg, root), ds)

if __name__ == "__main__":
    unittest.main()
