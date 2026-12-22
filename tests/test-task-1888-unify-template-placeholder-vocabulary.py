#!/usr/bin/env python3
# AI-hint: task 1888 -- every template {{token}} is declared in [templates.placeholders]; `mios new` leaves no residue and rejects undeclared tokens.
# AI-related: tools/lib/miosd.sh, src/mios-rs/mios-runtime/src/port/mios_new.rs, usr/share/mios/mios.toml, automation/98-drift-checks.sh
import os
import re
import shutil
import subprocess
import tempfile
import unittest

try:
    import tomllib
except ImportError:  # pragma: no cover
    import tomli as tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NEW = ["bash", os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-new"]
SSOT = os.path.join(ROOT, "usr/share/mios/mios.toml")
TOKEN = re.compile(r"\{\{([A-Za-z_][A-Za-z0-9_]*)\}\}")


def declared():
    with open(SSOT, "rb") as f:
        return set(tomllib.load(f)["templates"]["placeholders"])


def template_files(tdir):
    for dp, _, fs in os.walk(tdir):
        for fn in fs:
            if fn.endswith(".list"):
                continue
            yield os.path.join(dp, fn)


def run_new(args, scratch, tdir=None):
    env = dict(os.environ, MIOS_TOML=SSOT, MIOS_TOML_ROOT=ROOT, MIOS_DRIFT_CHECK_ROOT=scratch,
               MIOS_NEW_DATE="2026-07-17")
    if tdir:
        env["MIOS_TEMPLATES_DIR"] = tdir
    r = subprocess.run(NEW + args, cwd=ROOT, env=env, capture_output=True, text=True)
    if r.returncode == 127:  # no miosd is built; the message names the build command
        raise unittest.SkipTest(r.stderr.strip())
    return r


class PlaceholderVocabulary(unittest.TestCase):
    def test_every_template_token_is_declared(self):
        decl = declared()
        used = set()
        for f in template_files(os.path.join(ROOT, "usr/share/mios/templates")):
            with open(f, encoding="utf-8", errors="ignore") as fh:
                used |= set(TOKEN.findall(fh.read()))
        self.assertEqual(sorted(used - decl), [])

    def test_scaffold_every_type_has_zero_residue(self):
        types = run_new(["--list"], tempfile.gettempdir()).stdout.split()
        self.assertTrue(types)
        self.assertNotIn("placeholders", types)
        for t in types:
            with self.subTest(type=t):
                scratch = tempfile.mkdtemp(prefix="mios-1888-")
                try:
                    r = run_new([t, "probe-x"], scratch)
                    self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                    for dp, _, fs in os.walk(scratch):
                        for fn in fs:
                            with open(os.path.join(dp, fn), encoding="utf-8", errors="ignore") as fh:
                                self.assertEqual(TOKEN.findall(fh.read()), [], os.path.join(dp, fn))
                finally:
                    shutil.rmtree(scratch, ignore_errors=True)

    def test_undeclared_token_is_rejected(self):
        tdir = tempfile.mkdtemp(prefix="mios-1888-t-")
        scratch = tempfile.mkdtemp(prefix="mios-1888-")
        try:
            shutil.copy(os.path.join(ROOT, "usr/share/mios/templates/yaml"), os.path.join(tdir, "yaml"))
            with open(os.path.join(tdir, "yaml"), "a", encoding="utf-8") as f:
                f.write("\nrogue: {{not_declared_token}}\n")
            r = run_new(["yaml", "probe-x", "--out", os.path.join(scratch, "o.yaml")], scratch, tdir)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("not_declared_token", r.stdout + r.stderr)
            self.assertFalse(os.path.exists(os.path.join(scratch, "o.yaml")))
        finally:
            shutil.rmtree(tdir, ignore_errors=True)
            shutil.rmtree(scratch, ignore_errors=True)

    def test_placeholders_is_not_a_scaffold_type(self):
        scratch = tempfile.mkdtemp(prefix="mios-1888-")
        try:
            r = run_new(["placeholders", "x"], scratch)
            self.assertNotEqual(r.returncode, 0)
        finally:
            shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
