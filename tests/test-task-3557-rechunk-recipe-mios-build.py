#!/usr/bin/env python3
"""task_3557: one rechunk recipe in mios.toml; rechunk_max_layers defined once."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"


def load(text=None):
    return tomllib.loads(text if text is not None else TOML.read_text())


def check_recipe(cfg):
    """Return a list of problems with the recipe table."""
    r = cfg.get("build", {}).get("rechunk")
    if not isinstance(r, dict):
        return ["rechunk recipe table missing"]
    bad = []
    if r.get("reuse_previous") is not True or not r.get("previous_ref", "").endswith(":latest"):
        bad.append("recipe must pull the previous :latest")
    if r.get("output_name") != "same":
        bad.append("recipe must rechunk to the same name")
    if r.get("xattr_stage") != "bake" or r.get("xattr_key") != "user.component" or not r.get("xattr_components"):
        bad.append("user.component xattrs must be set in the bake")
    if "push" not in r.get("fail_closed_events", []):
        bad.append("rechunk failure on main must fail the job")
    if "rechunk_max_layers" in r:
        bad.append("rechunk_max_layers restated in the recipe")
    return bad


def definitions(text):
    return re.findall(r"^\s*rechunk_max_layers\s*=", text, re.M)


class Recipe(unittest.TestCase):
    def test_recipe_present(self):
        self.assertEqual(check_recipe(load()), [])

    def test_single_budget_definition(self):
        self.assertEqual(len(definitions(TOML.read_text())), 1)
        self.assertIsInstance(load()["build"]["rechunk_max_layers"], int)

    def test_negative_missing_recipe(self):
        cfg = load()
        del cfg["build"]["rechunk"]
        self.assertTrue(check_recipe(cfg))

    def test_negative_degrade_open(self):
        cfg = load()
        cfg["build"]["rechunk"]["fail_closed_events"] = ["pull_request"]
        self.assertIn("rechunk failure on main must fail the job", check_recipe(cfg))

    def test_negative_late_xattrs(self):
        cfg = load()
        cfg["build"]["rechunk"]["xattr_stage"] = "post-rechunk"
        self.assertTrue(check_recipe(cfg))

    def test_negative_second_definition(self):
        text = TOML.read_text() + "\n[build.rechunk2]\nrechunk_max_layers = 40\n"
        self.assertEqual(len(definitions(text)), 2)
        cfg = load(TOML.read_text())
        cfg["build"]["rechunk"]["rechunk_max_layers"] = 40
        self.assertTrue(check_recipe(cfg))


if __name__ == "__main__":
    unittest.main()
