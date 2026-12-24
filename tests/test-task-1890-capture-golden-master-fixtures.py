#!/usr/bin/env python3
# AI-hint: Byte-parity harness: `mios-new <type> <name>` CLI output == committed golden snapshot, date pinned via MIOS_NEW_DATE.
# AI-related: tools/lib/miosd.sh, src/mios-rs/mios-runtime/src/port/mios_new.rs, tests/templates/golden.snap, tools/test_templates_golden.py, usr/share/mios/mios.toml
"""Characterization oracle for the `mios new` scaffolder (task 1890)."""
import os
import re
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MIOS_NEW = ["bash", os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-new"]
GOLDEN = os.path.join(ROOT, "tests/templates/golden.snap")
TEMPLATES = os.path.join(ROOT, "usr/share/mios/templates")
PIN = "2026-07-17"  # the date baked into golden.snap

GOLDEN_EXTRA = os.path.join(ROOT, "tests/templates/golden-extra.snap")
# Types with no golden section. Must stay empty: every registered type has a fixture.
UNCOVERED = set()


def registered_types():
    with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
        tbl = tomllib.load(f).get("templates", {})
    return sorted(k for k in tbl if os.path.exists(os.path.join(TEMPLATES, k)))


def sections(text):
    parts = re.split(r"^--8<-- (\S+)\n", text, flags=re.M)
    return dict(zip(parts[1::2], parts[2::2]))


def scaffold(type_name, out, date=PIN):
    name = "0012-sample-test" if type_name == "adr" else "sample-test"
    env = dict(os.environ, MIOS_TEMPLATES_DIR=TEMPLATES, MIOS_NEW_DATE=date)
    r = subprocess.run(MIOS_NEW + ["--out", out, type_name, name],
                       cwd=ROOT, env=env, capture_output=True, text=True)
    if r.returncode == 127:  # no miosd is built; the message names the build command
        raise unittest.SkipTest(r.stderr.strip())
    return r


def read_tree(path):
    """Directory output as '== <relpath>' headed concatenation, sorted."""
    if not os.path.isdir(path):
        return read(path)
    out = []
    for dp, _, fs in os.walk(path):
        for f in fs:
            full = os.path.join(dp, f)
            out.append((os.path.relpath(full, path), read(full)))
    return "".join("== %s\n%s" % kv for kv in sorted(out))


def all_snaps():
    snaps = {}
    for g in (GOLDEN, GOLDEN_EXTRA):
        with open(g, "r", encoding="utf-8", newline="") as f:
            snaps.update(sections(f.read()))
    return snaps


def read(path):
    with open(path, "r", encoding="utf-8", newline="") as f:
        return f.read()


class GoldenParity(unittest.TestCase):
    def test_cli_output_matches_golden_for_every_covered_type(self):
        snaps = all_snaps()
        types = registered_types()
        self.assertGreaterEqual(len(types), 30)
        missing = set(types) - set(snaps)
        self.assertLessEqual(missing, UNCOVERED, "registered type with no golden fixture")
        with tempfile.TemporaryDirectory() as d:
            for t in sorted(set(types) & set(snaps)):
                out = os.path.join(d, t)
                r = scaffold(t, out)
                self.assertEqual(r.returncode, 0, (t, r.stdout, r.stderr))
                # mios-new substitutes {{path}} with the file's own path (task 1919);
                # the golden keeps the placeholder, so normalise the temp path back.
                got = read_tree(out).replace(os.path.abspath(out), "{{path}}")
                self.assertEqual(got, snaps[t], "output drifted from golden for " + t)

    def test_uncovered_types_scaffold_deterministically(self):
        with tempfile.TemporaryDirectory() as d:
            for t in sorted(UNCOVERED & set(registered_types())):
                a, b = os.path.join(d, "a-" + t), os.path.join(d, "b-" + t)
                self.assertEqual(scaffold(t, a).returncode, 0, t)
                self.assertEqual(scaffold(t, b).returncode, 0, t)
                self.assertEqual(read_tree(a), read_tree(b), t)

    def test_date_pin_is_honoured_and_changes_output(self):
        with tempfile.TemporaryDirectory() as d:
            a, b = os.path.join(d, "a"), os.path.join(d, "b")
            self.assertEqual(scaffold("adr", a, PIN).returncode, 0)
            self.assertEqual(scaffold("adr", b, "2031-02-03").returncode, 0)
            self.assertIn(PIN, read(a))
            self.assertNotIn(PIN, read(b))
            self.assertIn("2031-02-03", read(b))

    def test_mutated_snapshot_is_detected(self):
        snaps = all_snaps()
        with tempfile.TemporaryDirectory() as d:
            out = os.path.join(d, "o")
            self.assertEqual(scaffold("adr", out).returncode, 0)
            self.assertEqual(read(out), snaps["adr"])
            self.assertNotEqual(read(out), snaps["adr"] + " ")
            self.assertNotEqual(read(out), snaps["adr"].replace(PIN, "2000-01-01"))

    def test_every_registered_type_has_fixture_and_no_stale_ones(self):
        snaps = all_snaps()
        types = set(registered_types())
        self.assertEqual(types - set(snaps), set(), "registered type without golden fixture")
        self.assertEqual(set(snaps) - types, set(), "fixture for unregistered type")
        self.assertIn("rust-crate", snaps)
        self.assertIn("== Cargo.toml\n", snaps["rust-crate"])

    def test_unknown_type_fails(self):
        with tempfile.TemporaryDirectory() as d:
            self.assertNotEqual(scaffold("no-such-type", os.path.join(d, "o")).returncode, 0)


if __name__ == "__main__":
    unittest.main()
