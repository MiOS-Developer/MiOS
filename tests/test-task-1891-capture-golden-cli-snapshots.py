#!/usr/bin/env python3
# AI-hint: Golden stdout/stderr/exit snapshots of check-template-conformance on a scratch mini-tree.
# AI-related: usr/libexec/mios/check-template-conformance, automation/98-drift-checks.sh, tools/lib/miosd.sh, tools/native/mios-template-conform
# AI-functions: Conform, run, tree
"""Pins the CLI behaviour of the Law 16 conformance gate byte-for-byte.

Each case builds a scratch tree (five real files copied in to be checked, a
one-template mios.toml, one systemd unit), runs the tool from miosd with
MIOS_THEME_ROOT / MIOS_TOML_ROOT / --root pinned at it, and compares stdout,
stderr and exit code to the goldens below. MIOS_CONFORM_BIN points at nothing so
the separate native checker cannot take over; GIT_CEILING_DIRECTORIES keeps the tool
walking the scratch tree instead of the enclosing `/` repository.
"""
import os
import shutil
import subprocess
import tempfile
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LAUNCH = os.path.join(REPO, "tools/lib/miosd.sh")
UNIT = "etc/systemd/system/a.service"
GOOD = "# AI-hint: sample unit\n[Unit]\nDescription=a\n[Install]\nWantedBy=multi-user.target\n"
NOHDR = "[Unit]\nDescription=a\n[Install]\nWantedBy=multi-user.target\n"
NOINST = "# AI-hint: sample unit\n[Unit]\nDescription=a\n"
TOML = ("[ai_tag]\nmax_unconforming = 0\n"
        "[templates.unit]\nmatch = '^etc/systemd/system/[^/]+\\.service$'\n"
        "required_header = true\nrequired_markers = [\"[Unit]\", \"[Install]\"]\n")


def tree(base, unit_text, grandfather=False):
    root = os.path.join(base, "fx")
    for rel, src in (("usr/lib/mios/mios_toml.py", None), ("usr/libexec/mios/mios-ai-tag", None),
                     ("usr/lib/mios/mios_tools/__init__.py", None), ("usr/lib/mios/mios_tools/ai_tag.py", None),
                     ("usr/share/mios/reference/alias-derivation.tsv", None)):
        dst = os.path.join(root, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        shutil.copy(os.path.join(REPO, rel), dst)
    files = {"usr/share/mios/mios.toml": TOML, UNIT: unit_text}
    if grandfather:
        files["usr/share/mios/templates/conformance-grandfathered.list"] = UNIT + "\n"
    for rel, text in files.items():
        dst = os.path.join(root, rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        with open(dst, "w", encoding="utf-8") as f:
            f.write(text)
    return root


def run(base, root, *extra):
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": os.path.join(base, "home"),
           "GIT_CEILING_DIRECTORIES": base, "MIOS_CONFORM_BIN": os.path.join(base, "none"),
           "MIOS_THEME_ROOT": root, "MIOS_TOML_ROOT": root}
    env.update({k: os.environ[k] for k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR") if k in os.environ})
    p = subprocess.run([LAUNCH, "check-template-conformance", "--root", root, *extra], env=env,
                       capture_output=True, text=True)
    if p.returncode == 127:
        raise unittest.SkipTest("no miosd build: cd src/mios-rs && cargo build -p miosd")
    return p.stdout, p.stderr, p.returncode


class Conform(unittest.TestCase):
    def case(self, text, *extra, grandfather=False):
        base = tempfile.mkdtemp(prefix="mios-conform-")
        self.addCleanup(shutil.rmtree, base, True)
        return run(base, tree(base, text, grandfather), *extra)

    def test_conformant(self):
        self.assertEqual(self.case(GOOD),
                         ("[conformance] checked=6 unconforming=0 ceiling=0\n", "", 0))

    def test_missing_header(self):
        self.assertEqual(self.case(NOHDR), (
            "[conformance] checked=6 unconforming=1 ceiling=0\n",
            "Non-conforming files:\n"
            f"    {UNIT}: Missing AI-hint header (required by unit)\n"
            "FAIL: 1 unconforming files exceeds ceiling 0\n", 1))

    def test_missing_body_marker(self):
        self.assertEqual(self.case(NOINST), (
            "[conformance] checked=6 unconforming=1 ceiling=0\n",
            "Non-conforming files:\n"
            f"    {UNIT}: Missing required body marker '[Install]' (required by unit)\n"
            "FAIL: 1 unconforming files exceeds ceiling 0\n", 1))

    def test_grandfathered_is_skipped(self):
        self.assertEqual(self.case(NOHDR, grandfather=True),
                         ("[conformance] checked=5 unconforming=0 ceiling=0\n", "", 0))

    def test_negative_ceiling_flag_tolerates_but_still_reports(self):
        out, err, rc = self.case(NOHDR, "--max-unconforming", "1")
        self.assertEqual(rc, 0)
        self.assertEqual(out, "[conformance] checked=6 unconforming=1 ceiling=1\n")
        self.assertIn("Missing AI-hint header", err)
        self.assertNotIn("FAIL:", err)

    def test_negative_removing_header_flips_snapshot(self):
        self.assertNotEqual(self.case(GOOD), self.case(GOOD.split("\n", 1)[1]))

    def test_drift_gate_runs_the_golden_snapshots(self):
        with open(os.path.join(REPO, "automation/98-drift-checks.sh"), encoding="utf-8") as f:
            src = f.read()
        self.assertIn("test-task-1891-capture-golden-cli-snapshots.py", src)


if __name__ == "__main__":
    unittest.main()
