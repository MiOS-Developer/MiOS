#!/usr/bin/env python3
# AI-hint: task 2077 -- LF/no-BOM/trailing-newline determinism for resolver ingest, census and golden fixtures.
import fnmatch
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LINT = os.environ.get("MIOS_SSOT_LINT_BIN", "")  # optional prebuilt binary for the live case

PINNED = [
    "usr/share/mios/reference/env-baseline.txt",
    "usr/share/mios/names.generated.txt",
    "usr/share/mios/mios.toml",
    "tools/native/mios-golden/tests/x/fixture.txt",
]


def attr_patterns():
    pats = []
    for line in (ROOT / ".gitattributes").read_text().splitlines():
        parts = line.split()
        if len(parts) >= 2 and not line.startswith("#") and "eol=lf" in parts[1:]:
            pats.append(parts[0])
    return pats


def pinned(path):
    for p in attr_patterns():
        if p.count("**"):
            if fnmatch.fnmatch(path, p.replace("**/", "*").replace("/**", "/*")):
                return True
        elif fnmatch.fnmatch(path, p) and ("/" in p or "/" not in path):
            return True
    return False


def defects(b):
    d = []
    if b.startswith(b"\xef\xbb\xbf"):
        d.append("bom")
    if b"\r\n" in b:
        d.append("crlf")
    if b and not b.endswith(b"\n"):
        d.append("no-newline")
    return d


class GitAttributes(unittest.TestCase):
    def test_fixture_and_reference_paths_pinned_lf(self):
        for p in PINNED:
            self.assertTrue(pinned(p), p)

    def test_unrelated_path_not_claimed(self):  # negative
        self.assertFalse(pinned("usr/share/doc/other.txt"))


class Committed(unittest.TestCase):
    def test_pinned_files_clean(self):
        for p in PINNED[:3]:
            self.assertEqual(defects((ROOT / p).read_bytes()), [], p)

    def test_defect_detector_negative(self):
        self.assertEqual(defects(b"\xef\xbb\xbfa\r\nb"), ["bom", "crlf", "no-newline"])


class Sources(unittest.TestCase):
    def read(self, p):
        return (ROOT / p).read_text()

    def test_walk_ingest_module_registered(self):
        self.assertIn("normalize_text", self.read("tools/native/mios-ssot-walk/src/lib.rs"))
        self.assertIn("BOM", self.read("tools/native/mios-ssot-walk/src/ingest.rs"))

    def test_resolver_ingests_through_normalizer(self):
        self.assertIn("normalize_text", self.read("tools/native/mios-resolver/src/layers.rs"))
        self.assertGreaterEqual(self.read("tools/native/mios-resolver/src/emit.rs").count("normalize_text"), 2)

    def test_census_asserts_normalization(self):
        self.assertIn("normalize::defects", self.read("tools/native/mios-ssot-lint/src/census.rs"))


@unittest.skipUnless(LINT and Path(LINT).is_file(), "set MIOS_SSOT_LINT_BIN for the live census case")
class LiveCensus(unittest.TestCase):
    def run_census(self, mutate):
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as t:
            r = Path(t)
            for rel in ("usr/share/mios/reference/env-baseline.txt", "usr/share/mios/referenced_names.txt"):
                (r / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(ROOT / rel, r / rel)
            base = r / "census.tsv"
            env = dict(os.environ, MIOS_SSOT_LINT_ROOT=str(r))
            subprocess.run([LINT, "census", "--write", str(base)], env=env, check=True, capture_output=True)
            mutate(base, r)
            return subprocess.run([LINT, "census", "--check", str(base)], env=env, capture_output=True, text=True)

    def test_lf_baseline_passes(self):
        self.assertEqual(self.run_census(lambda b, r: None).returncode, 0)

    def test_crlf_baseline_fails(self):
        res = self.run_census(lambda b, r: b.write_bytes(b.read_bytes().replace(b"\n", b"\r\n")))
        self.assertEqual(res.returncode, 1)
        self.assertIn("CRLF", res.stderr)

    def test_bom_env_baseline_fails(self):
        res = self.run_census(lambda b, r: (r / "usr/share/mios/reference/env-baseline.txt").write_bytes(
            b"\xef\xbb\xbf" + (r / "usr/share/mios/reference/env-baseline.txt").read_bytes()))
        self.assertEqual(res.returncode, 1)
        self.assertIn("BOM", res.stderr)


if __name__ == "__main__":
    unittest.main()
