#!/usr/bin/env python3
"""Task 1928: one shared mios.toml reader (automation/lib/MiOS.Toml.psm1).

Run: python3 tests/test-task-1928-extract-four-times-duplicated.py
Never touches the real system: every scratch file lives in a private temp dir.
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MODULE = os.path.join(ROOT, "automation", "lib", "MiOS.Toml.psm1")
COMMON = os.path.join(ROOT, "installation", "mios-common.ps1")
VENDOR = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")

FIXTURE = """[net]
port = 8100   # trailing comment
big = 1_000
on = TRUE
off = false
ratio = 2.5
name = "a \\"q\\" b\\\\c\\td"
lit = 'C:\\raw\\path'
empty = ""
list = ["x", 'y', "z"]
nums = [1, 2, 3]
badnums = [1, two]
bare = hello world
[net.sub]
port = 9
"""

# Captured from the pre-extraction Get-MiosTomlValue (build-mios.ps1 @ 595f0a97d)
# against FIXTURE: section|key|default type|JSON of the returned value.
GOLDEN = [
    ("net", "port", "0", "8100"), ("net", "big", "0", "1000"),
    ("net", "on", "$false", "true"), ("net", "off", "$true", "false"),
    ("net", "name", "''", '"a \\"q\\" b\\\\c\\td"'), ("net", "lit", "''", '"C:\\\\raw\\\\path"'),
    ("net", "empty", "'dflt'", '"dflt"'), ("net", "list", "@()", '["x","y","z"]'),
    ("net", "nums", "@(0)", "[1,2,3]"), ("net", "bare", "''", '"hello world"'),
    ("net", "port", "''", '"8100"'), ("net.sub", "port", "0", "9"),
    ("net", "missing", "'d'", '"d"'), ("nope", "port", "7", "7"),
]

SOURCES = ("build-mios.ps1", "Get-MiOS.ps1")


def read(p):
    with open(p, encoding="utf-8") as f:
        return f.read()


def ps_files():
    out = []
    for base in ("", "automation", "installation"):
        top = os.path.join(ROOT, base)
        for dp, dn, fn in os.walk(top):
            if base == "":
                dn[:] = []
            for n in fn:
                if n.endswith((".ps1", ".psm1")):
                    out.append(os.path.join(dp, n))
    return out


def run_ps(body):
    d = tempfile.mkdtemp(prefix="t1928-")
    try:
        script = os.path.join(d, "t.ps1")
        with open(script, "w") as f:
            f.write("Import-Module '%s' -Force -DisableNameChecking\n%s\n" % (MODULE, body))
        r = subprocess.run(["pwsh", "-NoProfile", "-File", script],
                           capture_output=True, text=True, timeout=120, cwd=d)
        return r.returncode, r.stdout.strip(), r.stderr.strip()
    finally:
        shutil.rmtree(d)


def ps_lit(s):
    return "'" + s.replace("'", "''") + "'"


class StaticShape(unittest.TestCase):
    def count(self, name):
        n = 0
        for p in ps_files():
            n += len(re.findall(r"(?mi)^\s*function\s+%s\b" % re.escape(name), read(p)))
        return n

    def test_exactly_one_definition_each(self):
        self.assertEqual(self.count("Resolve-MiosTomlText"), 1)
        self.assertEqual(self.count("Get-MiosTomlValue"), 1)
        self.assertEqual(self.count("Get-MiosTomlValueFromLayers"), 1)

    def test_entrypoints_import_module_and_register_provider(self):
        for s in SOURCES:
            t = read(os.path.join(ROOT, s))
            self.assertIn("MiOS.Toml.psm1", t, s)
            self.assertIn("Set-MiosTomlLayerProvider", t, s)

    def test_negative_entrypoints_keep_no_regex_reader(self):
        # the old copies carried the scalar coercion (Get-MiosTomlStringArray etc. are other readers)
        for s in SOURCES:
            t = read(os.path.join(ROOT, s))
            self.assertNotIn("[ref]$n) { return $n }", t, s)
            self.assertNotIn("TryParse(($raw -replace", t, s)

    def test_common_imports_module(self):
        self.assertIn("MiOS.Toml.psm1", read(COMMON))


@unittest.skipUnless(shutil.which("pwsh"), "pwsh not installed")
class Behaviour(unittest.TestCase):
    def lookup(self, layers, sec, key, default, extra=""):
        arr = ",".join("[pscustomobject]@{Path=%s;Tier=%s;Text=%s}" % (ps_lit(p), ps_lit(t), ps_lit(x))
                       for p, t, x in layers)
        rc, out, err = run_ps("$global:LL=@(%s)\nSet-MiosTomlLayerProvider { $global:LL }\n"
                              "Get-MiosTomlValue -Section %s -Key %s -Default %s %s"
                              % (arr, ps_lit(sec), ps_lit(key), default, extra))
        self.assertEqual(rc, 0, err)
        return out

    def test_golden_fixture_matches_pre_extraction_reader(self):
        lines = ["$LL=@([pscustomobject]@{Path='v';Tier='vendor';Text=%s})" % ps_lit(FIXTURE),
                 "Set-MiosTomlLayerProvider { $LL }"]
        for sec, key, dflt, _ in GOLDEN:
            lines.append("$r=Get-MiosTomlValue -Section %s -Key %s -Default %s; ($r|ConvertTo-Json -Compress)"
                         % (ps_lit(sec), ps_lit(key), dflt))
        rc, out, err = run_ps("\n".join(lines))
        self.assertEqual(rc, 0, err)
        got = out.splitlines()
        self.assertEqual(got, [g[3] for g in GOLDEN])

    def test_layer_order_user_over_host_over_vendor(self):
        v = ("v", "vendor", "[terminal]\ncols = 80\n")
        h = ("h", "host", "[terminal]\ncols = 90\n")
        u = ("u", "user", "[terminal]\ncols = 99\n")
        self.assertEqual(self.lookup([u, h, v], "terminal", "cols", "0"), "99")
        self.assertEqual(self.lookup([h, v], "terminal", "cols", "0"), "90")
        self.assertEqual(self.lookup([v], "terminal", "cols", "0"), "80")

    def test_vendor_ssot_value(self):
        self.assertEqual(self.lookup([("v", "vendor", read(VENDOR))], "terminal", "cols", "0"), "80")

    def test_vendor_only_ignores_operator_layer(self):
        v = ("v", "vendor", "[a]\nn = 5\n")
        u = ("u", "host", "[a]\nn = 7\n")
        self.assertEqual(self.lookup([u, v], "a", "n", "0", "-VendorOnly"), "5")

    def test_source_path_selects_one_layer(self):
        v = ("v", "vendor", "[a]\nn = 5\n")
        u = ("u", "host", "[a]\nn = 7\n")
        self.assertEqual(self.lookup([u, v], "a", "n", "0", "-SourcePath 'v'"), "5")
        self.assertEqual(self.lookup([u, v], "a", "n", "3", "-SourcePath 'nowhere'"), "3")

    def test_negative_uncoercible_falls_through_to_next_layer(self):
        u = ("u", "host", "[a]\nn = notanumber\n")
        v = ("v", "vendor", "[a]\nn = 5\n")
        self.assertEqual(self.lookup([u, v], "a", "n", "0"), "5")

    def test_negative_missing_key_and_section_return_default(self):
        v = ("v", "vendor", "[terminal]\ncols = 80\n")
        self.assertEqual(self.lookup([v], "terminal", "nokey", "'dflt'"), "dflt")
        self.assertEqual(self.lookup([v], "nosuch", "cols", "7"), "7")

    def test_negative_no_provider_is_an_error_not_a_default(self):
        rc, out, err = run_ps("try { Get-MiosTomlValue -Section a -Key b -Default 1; 'RETURNED' } catch { 'THREW' }")
        self.assertEqual(out.splitlines()[-1], "THREW")

    def test_resolve_text_operator_only_skips_vendor(self):
        rc, out, err = run_ps(
            "Set-MiosTomlLayerProvider { @([pscustomobject]@{Path='v';Tier='vendor';Text='VEND'}) }\n"
            "'[' + (Resolve-MiosTomlText -OperatorOnly) + '][' + (Resolve-MiosTomlText) + ']'")
        self.assertEqual(out, "[][VEND]")


if __name__ == "__main__":
    unittest.main()
