#!/usr/bin/env python3
"""Glyph provenance, deterministic projections, and decorative web semantics."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
TOOL = ROOT / "tools/render-application-glyphs.py"
SPEC = importlib.util.spec_from_file_location("render_application_glyphs", TOOL)
GEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GEN)
SVG = "{http://www.w3.org/2000/svg}"


class TestGlyphProjection(unittest.TestCase):
    def test_checked_in_outputs_match(self):
        subprocess.run([sys.executable, TOOL, "--check"], check=True)
        data = GEN.load(ROOT)
        self.assertEqual(len(GEN.outputs(ROOT)), len(data["glyphs"]) + 2)

    def test_vectors_are_identical_on_web_and_desktop(self):
        data = GEN.load(ROOT)
        files = GEN.outputs(ROOT)
        web = json.loads(files[GEN.WEB].split("const GLYPHS = ", 1)[1].split(";\n", 1)[0])
        for key, paths in data["glyphs"].items():
            with self.subTest(key=key):
                page = ET.fromstring(web[key])
                desktop = ET.fromstring(files[GEN.XDG / f"mios-app-{key}-symbolic.svg"])
                self.assertEqual([e.attrib["d"] for e in page.findall("path")], paths)
                self.assertEqual([e.attrib["d"] for e in desktop.findall(SVG + "path")], paths)
                self.assertEqual(page.attrib["stroke"], "currentColor")
                self.assertEqual(page.attrib["aria-hidden"], "true")
                self.assertEqual(page.attrib["focusable"], "false")
                self.assertEqual(page.attrib["viewBox"], desktop.attrib["viewBox"])

    def test_inactive_states_have_distinct_geometry(self):
        glyphs = GEN.load(ROOT)["glyphs"]
        for active, inactive in (("camera", "camera-off"), ("mic", "mic-off"),
                                 ("fill", "frame"), ("record", "stop")):
            self.assertNotEqual(glyphs[active], glyphs[inactive])

    def test_markup_and_malformed_paths_are_rejected(self):
        for bad in ('M2 2"/><script>', 'M2 2Q3 4 5 6', 'M2 2A3 3 0 2 1 4 4', 'M2 2L4'):
            self.assertFalse(GEN.check_path(bad), bad)
        with self.assertRaises(ValueError):
            json.loads('{"version":1,"version":2}', object_pairs_hook=GEN.no_duplicates)

    def test_drift_check_is_non_mutating(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / GEN.CATALOG).parent.mkdir(parents=True)
            (root / GEN.CATALOG).write_bytes((ROOT / GEN.CATALOG).read_bytes())
            argv = [sys.executable, TOOL, "--root", root]
            subprocess.run(argv, check=True)
            bad = root / GEN.XDG / "mios-app-mic-symbolic.svg"
            bad.write_text("<svg/>", encoding="utf-8")
            check = subprocess.run(argv + ["--check"], capture_output=True, text=True)
            self.assertEqual(check.returncode, 1)
            self.assertIn("mios-app-mic-symbolic.svg", check.stderr)
            self.assertEqual(bad.read_text(encoding="utf-8"), "<svg/>")


if __name__ == "__main__":
    unittest.main()
