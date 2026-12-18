#!/usr/bin/env python3
# AI-hint: task_3550 -- the raw disk goes through miosd artifact-build (SSOT account + credential, root floor from [bootc_install].root_min_gb).
"""The raw recipe must reach the shared renderer like iso, qcow2 and vhdx,
and [deploy.artifacts.raw].size must not restate [bootc_install].root_min_gb."""
import os
import re
import tomllib
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))


def recipe(text, name):
    m = re.search(rf"^{name}:[^\n]*\n((?:[ \t]+[^\n]*\n|\n)*)", text, re.M)
    return m.group(1) if m else None


def raw_recipe_problems(text):
    body = recipe(text, "raw")
    if body is None:
        return ["no raw recipe"]
    out = []
    if "artifact-build raw" not in body:
        out.append("raw recipe does not call miosd artifact-build raw")
    if "bib.toml" in body or "podman run" in body:
        out.append("raw recipe mounts bib.toml itself, with no credential")
    return out


def raw_size_problems(ssot):
    art = ((ssot.get("deploy") or {}).get("artifacts") or {}).get("raw") or {}
    if "size" in art:
        return ["[deploy.artifacts.raw].size restates [bootc_install].root_min_gb"]
    return []


class RawDisk(unittest.TestCase):
    def setUp(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            self.ssot = tomllib.load(f)
        with open(os.path.join(ROOT, "Justfile")) as f:
            self.just = f.read()

    def test_raw_recipe_uses_the_renderer(self):
        self.assertEqual(raw_recipe_problems(self.just), [])

    def test_no_raw_size_key(self):
        self.assertEqual(raw_size_problems(self.ssot), [])

    def test_root_floor_is_the_one_source(self):
        self.assertIsInstance(self.ssot["bootc_install"]["root_min_gb"], int)

    def test_negative_bare_bib_mount_is_flagged(self):
        bad = "raw: build\n    sudo podman run --rm -v ./config/artifacts/bib.toml:/config.toml:ro X\n"
        self.assertTrue(raw_recipe_problems(bad))

    def test_negative_readded_size_is_flagged(self):
        self.ssot.setdefault("deploy", {}).setdefault("artifacts", {})["raw"] = {"size": "80 GiB"}
        self.assertTrue(raw_size_problems(self.ssot))


if __name__ == "__main__":
    unittest.main()
