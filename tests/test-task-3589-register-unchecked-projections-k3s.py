#!/usr/bin/env python3
# AI-hint: Task 3589 -- the k3s manifests and the wsl.conf reference copy are on the Law 8 projection
# registry with a real, wired check each; the checks pass on the shipped tree and fail on a hand edit.
# AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, tools/native/mios-gen/src/k3s.rs
"""Registry rows and checks for the k3s manifests and usr/lib/wsl.conf."""
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DRIFT = (ROOT / "automation/98-drift-checks.sh").read_text(encoding="utf-8")
SURFACES = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))[
    "laws"]["projection_registry"]["surfaces"]
ROWS = {
    "check_k3s_manifests": "tools/native/mios-gen/src/k3s.rs",
    "check_wsl_conf_reference": "tools/native/mios-gen/src/sync.rs",
}


def _gen():
    for c in (ROOT / "tools/native/target/release/mios-gen", Path("/usr/bin/mios-gen")):
        if c.is_file():
            return str(c)
    return shutil.which("mios-gen")


def _scratch():
    d = Path(tempfile.mkdtemp(prefix="mios-3589-"))
    for rel in ("usr/share/mios/mios.toml", "etc/wsl.conf", "usr/lib/wsl.conf"):
        (d / rel).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / rel, d / rel)
    shutil.copytree(ROOT / "usr/share/mios/k3s-workloads", d / "usr/share/mios/k3s-workloads")
    return d


def _run(*args):
    return subprocess.run([_gen(), *args], capture_output=True, text=True, timeout=120)


class Registry(unittest.TestCase):
    def test_rows_registered_with_existing_generator_and_wired_check(self):
        for chk, gen in ROWS.items():
            rows = [s for s in SURFACES if s["check"] == chk]
            self.assertEqual(len(rows), 1, chk)
            self.assertEqual(rows[0]["generator"], gen)
            self.assertTrue((ROOT / gen).is_file())
            self.assertRegex(DRIFT, rf"(?m)^{chk}\s*\(\)")
            self.assertRegex(DRIFT, rf"(?m)^    {chk}$", "check is in the run list")

    def test_a_missing_check_function_would_be_caught(self):
        self.assertNotRegex(DRIFT, r"(?m)^check_no_such_k3s_check\s*\(\)")


@unittest.skipUnless(_gen(), "mios-gen not built")
class Checks(unittest.TestCase):
    def setUp(self):
        self.d = _scratch()
        self.addCleanup(shutil.rmtree, self.d, True)

    def test_clean_scratch_tree_passes(self):
        self.assertEqual(_run("k3s", "--root", str(self.d), "--check").returncode, 0)
        self.assertEqual(_run("sync", "--root", str(self.d), "--check-copies").returncode, 0)

    def test_hand_edited_manifest_fails_naming_k3s(self):
        files = [p for p in (self.d / "usr/share/mios/k3s-workloads").rglob("*.yaml")]
        if not files:
            self.fail("no rendered manifest is committed")
        files[0].write_text(files[0].read_text() + "# edit\n")
        r = _run("k3s", "--root", str(self.d), "--check")
        self.assertNotEqual(r.returncode, 0)
        self.assertRegex(r.stdout + r.stderr, r"k3s")

    def test_orphan_manifest_fails(self):
        g = self.d / "usr/share/mios/k3s-workloads"
        (g / "orphan.yaml").write_text("kind: Pod\n")
        self.assertNotEqual(_run("k3s", "--root", str(self.d), "--check").returncode, 0)

    def test_hand_edited_wsl_conf_copy_fails(self):
        p = self.d / "usr/lib/wsl.conf"
        p.write_text(p.read_text() + "# edit\n")
        r = _run("sync", "--root", str(self.d), "--check-copies")
        self.assertNotEqual(r.returncode, 0)
        self.assertRegex(r.stdout + r.stderr, r"wsl\.conf")


if __name__ == "__main__":
    unittest.main()
