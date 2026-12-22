#!/usr/bin/env python3
# AI-hint: Task 1917 test: check-template-registry validates [templates.*] schema and templates-dir bijection.
# AI-related: usr/libexec/mios/check-template-registry, usr/share/mios/mios.toml, automation/98-drift-checks.sh
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Positive control on the real tree plus negative cases on scratch copies."""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))


def tool(name, *args, **kw):
    """Run a tool of the miosd that this checkout built."""
    r = subprocess.run([os.path.join(ROOT, "tools/lib/miosd.sh"), name, *args], capture_output=True, text=True, **kw)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())
    return r


def run(root):
    return tool("check-template-registry", "--root", root)


class Registry(unittest.TestCase):
    def scratch(self, toml_edit=None, drop=None, add=None):
        d = tempfile.mkdtemp(dir=os.environ.get("MIOS_TEST_TMP"))
        self.addCleanup(shutil.rmtree, d)
        os.makedirs(os.path.join(d, "usr/share/mios"))
        shutil.copytree(os.path.join(ROOT, "usr/share/mios/templates"), os.path.join(d, "usr/share/mios/templates"))
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml")) as fh:
            src = fh.read()
        if toml_edit:
            new = toml_edit(src)
            self.assertNotEqual(new, src)
            src = new
        with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
            fh.write(src)
        t = os.path.join(d, "usr/share/mios/templates")
        if drop:
            os.remove(os.path.join(t, drop))
        if add:
            with open(os.path.join(t, add), "w") as fh:
                fh.write("x\n")
        return d

    def bad(self, root, needle):
        r = run(root)
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn(needle, r.stderr)

    def test_real_tree_green(self):
        r = run(ROOT)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_registry_without_file(self):
        self.bad(self.scratch(drop="yaml"), "[templates.yaml] has no")

    def test_file_without_registry(self):
        self.bad(self.scratch(add="half-landed"), "templates/half-landed has no")

    def test_bad_comment_enum(self):
        def e(s):
            return re.sub(r'(\[templates\.yaml\]\n(?:.*\n)*?)comment = "\w+"', r'\1comment = "semicolon"', s, count=1)
        self.bad(self.scratch(e), "comment 'semicolon'")

    def test_uncompilable_match(self):
        self.bad(self.scratch(lambda s: re.sub(r'(\[templates\.yaml\]\nmatch = )"[^\n]*"', r'\1"^(unclosed$"', s, count=1)),
                 "does not compile")

    def test_unanchored_match(self):
        self.bad(self.scratch(lambda s: re.sub(r'(\[templates\.yaml\]\nmatch = )"[^\n]*"', r'\1"\\\\.ya?ml$"', s, count=1)),
                 "not anchored")

    def test_markers_not_list(self):
        self.bad(self.scratch(lambda s: re.sub(r'(\[templates\.yaml\]\n(?:.*\n)*?)required_markers = \[[^\n]*\]',
                                               r'\1required_markers = "x"', s, count=1)),
                 "required_markers must be a list")


if __name__ == "__main__":
    unittest.main()
