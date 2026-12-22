#!/usr/bin/env python3
# AI-hint: Golden fixture test runner for mios-new template generator across all 20 template types.
# AI-doc: usr/share/doc/mios/manual/tools.md

import os
import re
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# One file, one "--8<-- <type>" section per template type.
GOLDEN = os.path.join(ROOT, "tests/templates/golden.snap")

TYPES = [
    "adr", "roadmap-ws", "markdown-doc", "roadmap", "automation-step",
    "drift-check", "bash-verb", "bash-tool", "bash", "python-module",
    "python-test", "python-tool", "rust", "typescript", "powershell",
    "toml-config", "yaml", "json-schema", "systemd-unit", "quadlet"
]

def render_for_type(type_name):
    name = "0012-sample-test" if type_name == "adr" else "sample-test"
    with tempfile.TemporaryDirectory(prefix="mios-golden-") as scratch:
        out = os.path.join(scratch, "out")
        env = dict(os.environ, MIOS_NEW_DATE="2026-07-17")
        r = subprocess.run(["bash", os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-new",
                            type_name, name, "--out", out],
                           cwd=ROOT, env=env, capture_output=True, text=True)
        if r.returncode == 127:  # no miosd is built; the message names the build command
            raise unittest.SkipTest(r.stderr.strip())
        if r.returncode != 0:
            raise AssertionError("mios-new %s: %s%s" % (type_name, r.stdout, r.stderr))
        with open(out, "r", encoding="utf-8", newline="") as f:
            # The snapshot keeps {{path}} where the program writes the file's own path.
            return f.read().replace(out, "{{path}}")

def golden_sections(text):
    parts = re.split(r"^--8<-- (\S+)\n", text, flags=re.M)
    if parts[0]:
        raise ValueError("text before the first --8<-- marker")
    return dict(zip(parts[1::2], parts[2::2]))

class TestTemplatesGolden(unittest.TestCase):
    def test_all_templates_have_golden_fixtures(self):
        with open(GOLDEN, "r", encoding="utf-8", newline="") as f:
            sections = golden_sections(f.read())
        self.assertEqual(sorted(sections), sorted(TYPES), "golden.snap sections differ from TYPES")
        for t in TYPES:
            self.assertEqual(sections[t], render_for_type(t), f"Mismatch in golden snapshot for template '{t}'")

    def test_section_parser_is_two_sided(self):
        self.assertEqual(golden_sections("--8<-- a\nx\n--8<-- b\ny\n"), {"a": "x\n", "b": "y\n"})
        with self.assertRaises(ValueError):
            golden_sections("stray\n--8<-- a\nx\n")

if __name__ == "__main__":
    unittest.main()
