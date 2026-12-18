#!/usr/bin/env python3
"""Task 3558: Renovate config contract (best-practices, no docker:pinDigests,
no global automerge, cosign/syft/oras majors never auto-merge) and the
rust builder base coming from the SSOT."""
import json
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def load():
    return json.loads((ROOT / "renovate.json").read_text())


def blocks_majors(cfg, tool):
    """True when a rule matching `tool` majors sets automerge false and no later rule re-enables it."""
    state = None
    for r in cfg.get("packageRules", []):
        names = r.get("matchPackageNames", [])
        if "major" in r.get("matchUpdateTypes", []) and any(tool in n for n in names):
            state = r.get("automerge", state)
    return state is False


def check_cfg(cfg):
    errs = []
    ext = cfg.get("extends", [])
    if "config:best-practices" not in ext:
        errs.append("missing config:best-practices")
    if "docker:pinDigests" in ext:
        errs.append("docker:pinDigests present")
    if cfg.get("automerge") is True:
        errs.append("global automerge true")
    for t in ("cosign", "syft", "oras"):
        if not blocks_majors(cfg, t):
            errs.append(f"{t} major not blocked")
    return errs


class RenovateConfig(unittest.TestCase):
    def test_repo_config_clean(self):
        self.assertEqual(check_cfg(load()), [])

    def test_negative_global_automerge(self):
        c = load(); c["automerge"] = True
        self.assertIn("global automerge true", check_cfg(c))

    def test_negative_cosign_automerge(self):
        c = load()
        for r in c["packageRules"]:
            if any("cosign" in n for n in r.get("matchPackageNames", [])):
                r["automerge"] = True
        self.assertIn("cosign major not blocked", check_cfg(c))

    def test_negative_pindigests_preset(self):
        c = load(); c["extends"].append("docker:pinDigests")
        self.assertIn("docker:pinDigests present", check_cfg(c))


class BuilderFromSsot(unittest.TestCase):
    def test_rust_builder_in_ssot_and_used(self):
        toml = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.assertTrue(toml["image"]["rust_builder"].startswith("docker.io/library/rust:"))
        cf = (ROOT / "Containerfile").read_text()
        self.assertRegex(cf, r"(?m)^FROM \$\{RUST_BUILDER_IMAGE\} AS rust-builder$")
        self.assertIsNone(re.search(r"(?m)^FROM \S*rust:\S+ AS", cf))


if __name__ == "__main__":
    unittest.main()
