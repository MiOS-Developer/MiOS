#!/usr/bin/env python3
"""Task 3527: the literal `irm <Get-MiOS.ps1 URL> | iex` is described by the SSOT.

Checks [bootstrap].oneliner_url and [bootstrap.oneliner] in usr/share/mios/mios.toml:
every stage names a real SSOT key and a real install phase, the failure format
names step and key, and a resume ledger is declared. Includes negative cases.
"""
import re
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
URL_RE = re.compile(r"^https://raw\.githubusercontent\.com/[A-Za-z0-9_./%-]+/Get-MiOS\.ps1$")


def lookup(doc, dotted):
    cur = doc
    for part in dotted.split("."):
        if not isinstance(cur, dict) or part not in cur:
            return False
        cur = cur[part]
    return True


def check(doc):
    """Return a list of 'FAIL step=... ssot_key=...' problems; empty means valid."""
    out = []
    b = doc.get("bootstrap", {})
    if not URL_RE.match(str(b.get("oneliner_url", ""))):
        out.append("FAIL step=install ssot_key=bootstrap.oneliner_url: missing or not a raw Get-MiOS.ps1 URL")
    o = b.get("oneliner", {})
    fmt = o.get("failure_format", "")
    if "{step}" not in fmt or "{key}" not in fmt:
        out.append("FAIL step=install ssot_key=bootstrap.oneliner.failure_format: must name {step} and {key}")
    if not o.get("ledger"):
        out.append("FAIL step=install ssot_key=bootstrap.oneliner.ledger: no resume ledger")
    steps = o.get("steps", [])
    if [s.get("step") for s in steps] != ["install", "build", "runtime"]:
        out.append("FAIL step=install ssot_key=bootstrap.oneliner.steps: need install, build, runtime in order")
    phases = doc.get("install_phases", {}).get("full", {}).get("names", [])
    for s in steps:
        if not lookup(doc, s.get("key", "")):
            out.append(f"FAIL step={s.get('step')} ssot_key={s.get('key')}: key not in mios.toml")
        if s.get("gate") not in phases:
            out.append(f"FAIL step={s.get('step')} ssot_key=install_phases.full.names: gate {s.get('gate')!r} unknown")
    return out


class OneLiner(unittest.TestCase):
    def setUp(self):
        with open(TOML, "rb") as f:
            self.doc = tomllib.load(f)

    def test_ssot_valid(self):
        self.assertEqual(check(self.doc), [])

    def test_bad_url_rejected(self):
        self.doc["bootstrap"]["oneliner_url"] = "http://evil.example/x.ps1"
        self.assertTrue(any("oneliner_url" in p for p in check(self.doc)))

    def test_unknown_key_names_step_and_key(self):
        self.doc["bootstrap"]["oneliner"]["steps"][1]["key"] = "bootstrap.nope"
        probs = check(self.doc)
        self.assertTrue(any(re.search(r"(FAIL|ERROR).*step=build.*bootstrap\.nope", p) for p in probs))

    def test_missing_ledger_rejected(self):
        del self.doc["bootstrap"]["oneliner"]["ledger"]
        self.assertTrue(any("ledger" in p for p in check(self.doc)))

    def test_malformed_toml_fails(self):
        with self.assertRaises(tomllib.TOMLDecodeError):
            tomllib.loads("[bootstrap\noneliner_url = ")


if __name__ == "__main__":
    sys.exit(unittest.main(verbosity=1))
