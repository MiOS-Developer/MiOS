#!/usr/bin/env python3
# AI-hint: Checks that the A2A discovery tool imports its sibling through the mios_tools package, and that the coverage and conformance gates apply the same tagging rules as mios-ai-tag.
# AI-related: usr/lib/mios/mios_tools/, tools/lib/miosd.sh, usr/libexec/mios/check-template-conformance, usr/libexec/mios/mios-a2a-discover, usr/libexec/mios/mios-ai-hint-coverage
# AI-functions: TestMiosToolsImports
"""Run as `python3 tests/test-task-1715-replace-sourcefileloader-dynamic-import.py`."""
import json
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LIBEXEC = os.path.join(ROOT, "usr/libexec/mios")
LIB = os.path.join(ROOT, "usr/lib/mios")
DISCOVER = os.path.join(LIBEXEC, "mios-a2a-discover")


def read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


def write(root, rel, body):
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as fh:
        fh.write(body)


def tool(name, root, *args, **env):
    drop = ("CI", "MIOS_STRICT", "MIOS_DRIFT_REQUIRE_TOOLS")
    env = dict({k: v for k, v in os.environ.items() if k not in drop}, MIOS_THEME_ROOT=root, MIOS_TOML_ROOT=root,
               MIOS_CONFORM_BIN="/nonexistent", GIT_CEILING_DIRECTORIES=os.path.dirname(root), **env)
    r = subprocess.run([os.path.join(ROOT, "tools/lib/miosd.sh"), name, "--root", root, *args],
                       capture_output=True, text=True, env=env)
    if r.returncode == 127:
        raise unittest.SkipTest("no miosd build: cd src/mios-rs && cargo build -p miosd")
    return r


class TestMiosToolsImports(unittest.TestCase):
    def test_no_dynamic_loader_left(self):
        for needle in ("SourceFileLoader", "spec_from_loader"):
            self.assertNotIn(needle, read(DISCOVER))

    def test_tools_import_through_package(self):
        self.assertIn("from mios_tools import a2a_mdns", read(DISCOVER))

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

    def test_hint_coverage_counts_a_tagged_file(self):
        with tempfile.TemporaryDirectory() as d:
            write(d, "a.sh", b"#!/bin/bash\n# AI-hint: tagged\ntrue\n")
            r = tool("mios-ai-hint-coverage", d, "--max-untagged", "0")
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertIn("tagged=1/1", r.stdout)

    def test_gates_and_tagger_agree_on_files_and_hints(self):
        with tempfile.TemporaryDirectory() as d:
            write(d, "usr/share/mios/mios.toml", b"# AI-hint: ssot\n[ai_tag]\nmax_unconforming = 0\n"
                                                 b"[templates.any]\nmatch = '.'\nrequired_header = true\n")
            write(d, "tagged.sh", b"#!/bin/bash\n# AI-hint: tagged\n")
            write(d, "bare.sh", b"#!/bin/bash\ntrue\n")
            write(d, "empty-hint.py", b"# AI-hint: \n# AI-related: x\n")
            write(d, "wrapped.md", b"<!-- AI-hint: \n     wrapped text -->\n")
            write(d, "nothing-after.md", b"<!-- AI-hint:\n     wrapped text -->\n")
            write(d, "script", b"#!/bin/sh\ntrue\n")
            write(d, "plain", b"no shebang\n")
            write(d, "binary.sh", b"#!/bin/sh\n\0")
            write(d, "node_modules/x.js", b"1\n")
            write(d, "TASKS.md", b"tasks\n")
            code = ("import json, sys; sys.path.insert(0, %r)\n"
                    "from mios_tools import ai_tag as t\n"
                    "ps = list(t.walk([%r]))\n"
                    "print(json.dumps([len(ps), sorted(p for p in ps if not t.hint_for(p, open(p).read(), %r))]))"
                    % (LIB, d, d))
            r = subprocess.run([sys.executable, "-I", "-c", code], capture_output=True, text=True,
                               env=dict(os.environ, GIT_CEILING_DIRECTORIES=os.path.dirname(d)))
            self.assertEqual(r.returncode, 0, r.stderr)
            total, missing = json.loads(r.stdout)
            self.assertEqual([os.path.relpath(p, d) for p in missing],
                             ["bare.sh", "empty-hint.py", "nothing-after.md", "script"])

            coverage = json.loads(tool("mios-ai-hint-coverage", d, "--json").stdout)
            self.assertEqual((coverage["total"], coverage["missing"]), (total, missing))

            r = tool("check-template-conformance", d)
            self.assertEqual(r.returncode, 1, r.stderr)
            self.assertIn(f"checked={total} unconforming={len(missing)} ", r.stdout)
            for p in missing:
                self.assertIn(f"    {os.path.relpath(p, d)}: Missing AI-hint header", r.stderr)

    def test_conformance_fails_closed_when_it_checked_nothing(self):
        with tempfile.TemporaryDirectory() as d:
            for strict in ({"CI": "true"}, {"MIOS_STRICT": "1"}, {"MIOS_DRIFT_REQUIRE_TOOLS": "1"}):
                r = tool("check-template-conformance", d, **strict)
                self.assertEqual(r.returncode, 1, r.stderr)
                self.assertIn("template conformance cannot be enforced (strict run)", r.stderr)
            r = tool("check-template-conformance", d, CI="false")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("skipping conformance check (interactive run)", r.stderr)

    def test_conformance_fails_closed_without_templates(self):
        with tempfile.TemporaryDirectory() as d:
            write(d, "usr/share/mios/mios.toml", b"# AI-hint: ssot\n[ai_tag]\nmax_unconforming = 0\n")
            r = tool("check-template-conformance", d)
            self.assertEqual(r.returncode, 1, r.stderr)
            self.assertIn("FAIL: [templates] section in mios.toml is missing or empty", r.stderr)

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
