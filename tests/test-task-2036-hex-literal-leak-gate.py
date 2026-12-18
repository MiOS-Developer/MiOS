#!/usr/bin/env python3
# AI-hint: task_2036 -- the hex-literal-leak drift gate flags a palette #RRGGBB outside templates, fixtures and the SSOT allowlist.
"""Runs `tools/drift-checks.py hex-literal-leak` against scratch git repos and the real tree."""
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
CHECK = os.path.join(ROOT, "tools", "drift-checks.py")
PAL = "#" + "425780"  # split so this file never carries the literal itself (the gate scans tests/)

TOML = '''[colors]
canvas = "%s"
[security.hex_literal_allowlist]
exempt_files = ['^legacy/old\\.css$', '^usr/share/mios/mios\\.toml$']
'''


def gate(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    return subprocess.run([sys.executable, CHECK, "hex-literal-leak"], env=env,
                          capture_output=True, text=True)


class Scratch(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="hexleak-")
        self.addCleanup(shutil.rmtree, self.d, True)
        self.put("usr/share/mios/mios.toml", TOML % PAL)

    def put(self, rel, text):
        p = os.path.join(self.d, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as fh:
            fh.write(text)

    def run_gate(self):
        env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
        subprocess.run(["git", "init", "-q", self.d], check=True, env=env)
        subprocess.run(["git", "-C", self.d, "add", "-A"], check=True, env=env)
        return gate(self.d)

    def test_clean_tree_passes(self):
        self.put("usr/bin/tool", "echo hello\n")
        r = self.run_gate()
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_new_palette_hex_fails_with_location(self):
        self.put("usr/bin/tool", "x\ncolor=%s\n" % PAL.lower())
        r = self.run_gate()
        self.assertEqual(r.returncode, 1)
        self.assertIn("usr/bin/tool:2", r.stderr)

    def test_templates_fixtures_and_allowlist_are_exempt(self):
        self.put("usr/share/mios/theme/templates/a.css.tmpl", "c=%s\n" % PAL)
        self.put("usr/share/mios/theme/fixtures/a.json", "c=%s\n" % PAL)
        self.put("legacy/old.css", "c=%s\n" % PAL)
        r = self.run_gate()
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_allowlist_is_exact_not_a_prefix(self):
        self.put("legacy/old.css.new", "c=%s\n" % PAL)
        self.assertEqual(self.run_gate().returncode, 1)

    def test_non_palette_hex_and_short_hex_pass(self):
        self.put("usr/bin/tool", "a=#123456 b=#abc c=#4257801\n")
        self.assertEqual(self.run_gate().returncode, 0)

    def test_missing_palette_fails_closed(self):
        self.put("usr/share/mios/mios.toml", "[x]\na=1\n")
        self.assertEqual(self.run_gate().returncode, 1)


class RealTree(unittest.TestCase):
    def test_current_tree_passes(self):
        r = gate(ROOT)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
