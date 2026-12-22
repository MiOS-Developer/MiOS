#!/usr/bin/env python3
# AI-hint: Checks that the mios_tools Python package and its mios-ai-tag wrapper load, and that the coverage and conformance gates apply the same tagging rules as mios-ai-tag.
# AI-related: usr/lib/mios/mios_tools/, tools/lib/miosd.sh, usr/libexec/mios/check-template-conformance, usr/libexec/mios/mios-ai-tag, usr/libexec/mios/mios-ai-hint-coverage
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


def write(root, rel, body):
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as fh:
        fh.write(body)


def tool(name, root, *args):
    env = dict(os.environ, MIOS_THEME_ROOT=root, MIOS_TOML_ROOT=root,
               MIOS_CONFORM_BIN="/nonexistent", GIT_CEILING_DIRECTORIES=os.path.dirname(root))
    r = subprocess.run([os.path.join(ROOT, "tools/lib/miosd.sh"), name, "--root", root, *args],
                       capture_output=True, text=True, env=env)
    if r.returncode == 127:
        raise unittest.SkipTest("no miosd build: cd src/mios-rs && cargo build -p miosd")
    return r


class TestMiosToolsImports(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
