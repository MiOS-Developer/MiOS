#!/usr/bin/env python3
# AI-hint: task 3548 - the ISO recipe must leave Anaconda able to apply the rendered kickstart user/sshkey lines.
"""config/artifacts/iso.toml: the kickstart account lines are appended per
build (artifacts.rs render); Anaconda only honours them when its Users module
is enabled, and the committed recipe carries no credential command itself."""
import os
import tomllib
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
USERS = "org.fedoraproject.Anaconda.Modules.Users"
CREDS = ("user", "sshkey", "rootpw")


def problems(recipe: dict) -> list[str]:
    out = []
    inst = recipe.get("customizations", {}).get("installer", {})
    if USERS in inst.get("modules", {}).get("disable", []):
        out.append("kickstart user/sshkey ignored: Anaconda Users module disabled")
    ks = inst.get("kickstart", {}).get("contents", "")
    if not ks:
        out.append("kickstart contents missing")
    for line in ks.splitlines():
        if line.split(None, 1)[:1] and line.split()[0] in CREDS:
            out.append(f"kickstart carries committed credential command {line.split()[0]}")
    return out


class IsoRecipe(unittest.TestCase):
    def test_committed_recipe(self):
        with open(os.path.join(ROOT, "config/artifacts/iso.toml"), "rb") as f:
            self.assertEqual(problems(tomllib.load(f)), [])

    def test_negative_users_module_disabled(self):
        r = {"customizations": {"installer": {"modules": {"disable": [USERS]}, "kickstart": {"contents": "text\n"}}}}
        self.assertTrue(any("Users module" in p for p in problems(r)))

    def test_negative_committed_sshkey(self):
        r = {"customizations": {"installer": {"kickstart": {"contents": "text\nsshkey --username=x \"k\"\n"}}}}
        self.assertTrue(any("sshkey" in p for p in problems(r)))


if __name__ == "__main__":
    unittest.main()
