#!/usr/bin/env python3
# AI-hint: Minimal Fedora service families keep daemons isolated, authenticated, and sourced from versioned OCI/RPM.
"""Service family isolation contract."""

from __future__ import annotations

import copy
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import service_families as fam  # noqa: E402

MERGED = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


class Families(unittest.TestCase):
    def test_vendor_families_are_isolated_and_sourced(self):
        families = fam.load(MERGED)
        for required in ("identity", "dns", "mesh", "storage", "cluster", "remote-desktop",
                         "datastore", "inference", "forge"):
            self.assertIn(required, families)
            self.assertTrue(families[required]["members"])
        self.assertEqual(fam.problems(MERGED), [])

    def test_k3s_is_not_the_datastore_or_identity_container(self):
        families = fam.load(MERGED)
        self.assertTrue(any("k3s" in m for m in families["cluster"]["members"]))
        self.assertFalse(any("k3s" in m for m in families["datastore"]["members"]))
        self.assertFalse(any("k3s" in m for m in families["identity"]["members"]))

    def test_negative_all_privileged_family_fails(self):
        broken = copy.deepcopy(MERGED)
        broken["services"]["families"]["dns"]["privilege"] = "all-privileged"
        self.assertTrue(any("all-privileged" in p or "every daemon privileged" in p
                            for p in fam.problems(broken)))

    def test_negative_shared_member_fails(self):
        broken = copy.deepcopy(MERGED)
        member = broken["services"]["families"]["dns"]["members"][0]
        broken["services"]["families"]["cluster"]["members"].append(member)
        self.assertTrue(any("listed in" in p or "shared across" in p for p in fam.problems(broken)))

    def test_negative_missing_image_fails(self):
        broken = copy.deepcopy(MERGED)
        broken["containers"]["mios-adguard"]["Container"]["Image"] = ""
        self.assertTrue(any("missing versioned OCI Image" in p for p in fam.problems(broken)))


if __name__ == "__main__":
    unittest.main()
