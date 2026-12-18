#!/usr/bin/env python3
"""Task 2391: mutation audit of the Python heredocs that remain in automation/98-drift-checks.sh.

Each heredoc is run through its check function against a scratch copy of the needed
files (MIOS_DRIFT_CHECK_ROOT), first unmodified (must be green), then with one edit
that should turn it red (must report a VIOLATION). The audit table in
docs/design/audits/gate-heredocs-2391.md is verified against this file's cases.
"""
import json, os, re, shutil, subprocess, tempfile, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
GATE = REPO / "automation" / "98-drift-checks.sh"
AUDIT = REPO / "docs" / "design" / "audits" / "gate-heredocs-2391.md"
FILES = [
    "automation/98-drift-checks.sh", "usr/lib/mios/log.sh", "usr/share/mios/mios.toml",
    "usr/share/mios/ventoy/ventoy.json", "usr/share/mios/ventoy/mios-kickstart.cfg",
    "tools/install.sh", "usr/libexec/mios/mios-stage-oci-archive",
    "installation/mios-common.sh", "installation/mios-common.ps1",
]


def run_check(root: Path, func: str):
    # Hard refusal: never run a check against the real tree or the system root.
    assert root.resolve() not in (Path("/"), REPO.resolve()), "refusing real root"
    env = {**os.environ, "MIOS_DRIFT_CHECK_ROOT": str(root)}
    p = subprocess.run(["bash", str(root / "automation/98-drift-checks.sh"), func],
                       env=env, capture_output=True, text=True, timeout=120, cwd=root)
    return p.returncode, p.stdout + p.stderr


class Scratch(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory(prefix="mios-2391-")
        self.root = Path(self.td.name)
        for rel in FILES:
            src = REPO / rel
            if src.is_file():
                (self.root / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, self.root / rel)
        self.addCleanup(self.td.cleanup)

    def edit(self, rel, fn):
        p = self.root / rel
        p.write_text(fn(p.read_text()))

    def red(self, func, needle):
        rc, out = run_check(self.root, func)
        self.assertNotEqual(rc, 0, out)
        self.assertIn("VIOLATION", out)
        self.assertIn(needle, out)


class VentoyHeredoc(Scratch):
    F = "check_deploy_plane"
    V = "usr/share/mios/ventoy/ventoy.json"

    def test_green_baseline(self):
        rc, out = run_check(self.root, self.F)
        self.assertEqual(rc, 0, out)

    def test_wrong_plugin_key_red(self):
        self.edit(self.V, lambda s: s.replace('"auto_install"', '"autoinstall"'))
        self.red(self.F, "no \"auto_install\" plugin list")

    def test_swapped_template_red(self):
        self.edit(self.V, lambda s: s.replace('"template":"/ventoy/mios-kickstart.cfg"', '"template":"/ventoy/other.cfg"'))
        self.red(self.F, "does not bind")

    def test_one_of_two_duplicate_bindings_is_not_enough_to_trip(self):
        # Verdict note: the heredoc keys on basenames, so editing a single one of
        # the two entries per ISO stays green (set semantics). Pinned, not hidden.
        self.edit(self.V, lambda s: s.replace('"template":"/ventoy/mios-kickstart.cfg"', '"template":"/ventoy/other.cfg"', 1))
        rc, out = run_check(self.root, self.F)
        self.assertEqual(rc, 0, out)

    def test_unparseable_red(self):
        self.edit(self.V, lambda s: s + "{")
        self.red(self.F, "unparseable")


class OciArchiveHeredoc(Scratch):
    F = "check_oci_archive_path"
    T = "usr/share/mios/mios.toml"

    def test_green_baseline(self):
        rc, out = run_check(self.root, self.F)
        self.assertEqual(rc, 0, out)

    def test_missing_key_red(self):
        self.edit(self.T, lambda s: re.sub(r"(?m)^\s*image_archive\s*=.*\n", "", s))
        self.red(self.F, "image_archive is missing")

    def test_empty_key_red(self):
        self.edit(self.T, lambda s: re.sub(r'(?m)^(\s*image_archive\s*=).*$', r'\1 ""', s))
        self.red(self.F, "image_archive is missing")


class AuditTable(unittest.TestCase):
    def test_every_audited_heredoc_has_a_verdict(self):
        # Heredocs added to the gate after the audit are listed in the audit doc as
        # unaudited; this pins that each verdict row still names a live check with a heredoc.
        gate = GATE.read_text()
        self.assertTrue(AUDIT.is_file(), "audit table missing")
        txt = AUDIT.read_text()
        rows = re.findall(r"(?m)^\|\s*(check_\w+)\s*\|[^|]*\|\s*(RED-CONFIRMED|UN-FAILABLE[^|]*)\s*\|", txt)
        self.assertGreaterEqual(len(rows), 2)
        for func, _ in rows:
            m = re.search(r"(?ms)^%s\(\)\s*\{(.*?)^\}" % func, gate)
            self.assertIsNotNone(m, f"{func} missing from gate")
            self.assertRegex(m.group(1), r"<<'?PY")

    def test_refuses_real_root(self):
        with self.assertRaises(AssertionError):
            run_check(REPO, "check_deploy_plane")


if __name__ == "__main__":
    unittest.main()
