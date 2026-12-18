#!/usr/bin/env python3
# AI-hint: Task 1715 test: the three tools import siblings via the mios_tools package, with no SourceFileLoader/spec_from_loader, and the wrappers still work.
# AI-related: usr/lib/mios/mios_tools/, usr/libexec/mios/check-template-conformance, usr/libexec/mios/mios-a2a-discover, usr/libexec/mios/mios-ai-hint-coverage
# AI-functions: TestMiosToolsImports
"""Run as `python3 tests/test-task-1715-replace-sourcefileloader-dynamic-import.py`."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LIBEXEC = os.path.join(ROOT, "usr/libexec/mios")
LIB = os.path.join(ROOT, "usr/lib/mios")
TOOLS = ("check-template-conformance", "mios-a2a-discover", "mios-ai-hint-coverage")


def read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


class TestMiosToolsImports(unittest.TestCase):
    def test_no_dynamic_loader_left(self):
        for t in TOOLS:
            src = read(os.path.join(LIBEXEC, t))
            for needle in ("SourceFileLoader", "spec_from_loader"):
                self.assertNotIn(needle, src, f"{t} still uses {needle}")

    def test_tools_import_through_package(self):
        want = {"check-template-conformance": "ai_tag", "mios-a2a-discover": "a2a_mdns",
                "mios-ai-hint-coverage": "ai_tag"}
        for t, mod in want.items():
            self.assertIn(f"from mios_tools import {mod}", read(os.path.join(LIBEXEC, t)), t)

    def test_package_modules_expose_the_api(self):
        code = ("import sys; sys.path.insert(0, %r)\n"
                "from mios_tools import ai_tag, a2a_mdns\n"
                "assert callable(ai_tag.walk) and callable(ai_tag.existing_hint)\n"
                "assert callable(a2a_mdns.browse) and callable(a2a_mdns.main)\n" % LIB)
        r = subprocess.run([sys.executable, "-I", "-c", code], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_hyphenated_wrappers_still_run(self):
        r = subprocess.run([sys.executable, os.path.join(LIBEXEC, "mios-ai-tag"), "--help"],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("usage: mios-ai-tag", r.stdout)

    def test_hint_coverage_uses_package_tagger(self):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "a.sh"), "w") as fh:
                fh.write("#!/bin/bash\n# AI-hint: tagged\ntrue\n")
            r = subprocess.run([sys.executable, os.path.join(LIBEXEC, "mios-ai-hint-coverage"),
                                "--root", d, "--max-untagged", "0"], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertIn("tagged=1/1", r.stdout)

    def test_conformance_fails_closed_without_package_tagger(self):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "usr/lib/mios"))
            shutil.copy2(os.path.join(LIB, "mios_toml.py"), os.path.join(d, "usr/lib/mios/mios_toml.py"))
            env = dict(os.environ, MIOS_THEME_ROOT=d, MIOS_TOML_ROOT=d, CI="true")
            r = subprocess.run([sys.executable, os.path.join(LIBEXEC, "check-template-conformance"),
                                "--root", d], capture_output=True, text=True, env=env)
            self.assertEqual(r.returncode, 1, r.stderr)
            self.assertIn("mios-ai-tag was not found", r.stderr)

    def test_discover_degrades_open_without_mdns_module(self):
        code = ("import sys, importlib.machinery as m, importlib.util as u\n"
                "sys.path[:] = [p for p in sys.path if 'mios' not in p]\n"
                "l = m.SourceFileLoader('d', %r); s = u.spec_from_loader('d', l)\n"
                "mod = u.module_from_spec(s); l.exec_module(mod)\n"
                "sys.modules['mios_tools'] = None\n"
                "print(mod._mdns_candidates({}))\n" % os.path.join(LIBEXEC, "mios-a2a-discover"))
        r = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.strip(), "[]")


if __name__ == "__main__":
    unittest.main()
