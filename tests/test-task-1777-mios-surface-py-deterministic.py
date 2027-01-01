#!/usr/bin/env python3
# AI-hint: Task 1777: mios_surface.py is typed, validates a pydantic record, and regenerates byte-identically.
"""Task 1777: mios_surface.py is typed, validates a pydantic record, and regenerates byte-identically."""
import importlib.util
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SURF = ROOT / "usr/lib/mios/agent-pipe/mios_surface.py"
SERVER = ROOT / "usr/lib/mios/agent-pipe/server.py"
GOLDEN = ROOT / "usr/share/mios/ai/v1/surface.generated.json"


def load():
    spec = importlib.util.spec_from_file_location("mios_surface_t1777", SURF)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


def run(*args, cwd=None):
    return subprocess.run([sys.executable, str(SURF), *args], capture_output=True, text=True, cwd=cwd)


class SurfaceDeterminism(unittest.TestCase):
    def test_record_model_exists_and_rejects_bad_shapes(self):
        m = load()
        good = {"routes": ["GET / -> a"], "provided": ["a", "b"], "counts": {"routes": 1, "provided": 2}}
        self.assertEqual(list(m.validate_record(good)), ["routes", "provided", "counts"])
        for bad in (
            {**good, "routes": ["b", "a"], "counts": {"routes": 2, "provided": 2}},   # unsorted
            {**good, "provided": ["a", "a"], "counts": {"routes": 1, "provided": 2}},  # duplicate
            {**good, "counts": {"routes": 9, "provided": 2}},                          # count mismatch
            {**good, "extra": 1},                                                      # unknown key
        ):
            with self.assertRaises(ValueError):
                m.validate_record(bad)

    def test_package_output_is_byte_identical_and_host_path_free(self):
        a = run(str(SERVER), "--package")
        b = run(str(SERVER), "--package", cwd=tempfile.gettempdir())
        self.assertEqual(a.returncode, 0, a.stderr)
        self.assertEqual(a.stdout, b.stdout)
        self.assertNotIn(str(ROOT), a.stdout)
        self.assertNotIn(tempfile.gettempdir() + "/", a.stdout)

    def test_out_twice_identical_and_matches_golden(self):
        with tempfile.TemporaryDirectory() as d:
            o1, o2 = pathlib.Path(d, "1.json"), pathlib.Path(d, "2.json")
            self.assertEqual(run(str(SERVER), "--package", "--out", str(o1)).returncode, 0)
            self.assertEqual(run(str(SERVER), "--package", "--out", str(o2)).returncode, 0)
            self.assertEqual(o1.read_bytes(), o2.read_bytes())
            self.assertEqual(o1.read_bytes(), GOLDEN.read_bytes())

    def test_golden_validates_against_record(self):
        import json
        m = load()
        text = GOLDEN.read_text(encoding="utf-8")
        self.assertEqual(m.render(json.loads(text)), text)

    def test_mypy_strict_clean(self):
        if shutil.which("mypy") is None and subprocess.run(
                [sys.executable, "-m", "mypy", "--version"], capture_output=True).returncode != 0:
            self.skipTest("mypy not installed")
        r = subprocess.run([sys.executable, "-m", "mypy", "--strict", "--follow-imports=silent", str(SURF)],
                           capture_output=True, text=True, cwd=SURF.parent)
        self.assertEqual(r.returncode, 0, r.stdout)


if __name__ == "__main__":
    unittest.main()
