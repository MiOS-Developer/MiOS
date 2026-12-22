#!/usr/bin/env python3
# AI-hint: Tests that no build path of an image passes or bakes a password: the owner's login is made locked, and mios-owner-password fills it at runtime.
# AI-related: usr/libexec/mios/mios-owner-password, automation/11-user.sh, Containerfile, Justfile, usr/libexec/mios/mios-build-driver
# AI-functions: BuildBakesNoPasswordTest
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", "..", ".."))


class BuildBakesNoPasswordTest(unittest.TestCase):
    def _read(self, rel):
        with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
            return f.read()

    def test_no_build_path_passes_or_bakes_a_password(self):
        for rel in ("Containerfile", "Justfile", "usr/libexec/mios/mios-build-driver"):
            text = self._read(rel)
            self.assertNotIn("id=mios_user_password_hash", text, rel)
            self.assertNotIn("bake-hash", text, rel)
        user = self._read("automation/11-user.sh")
        self.assertNotIn("chpasswd", user)
        self.assertIn("usermod -p '!*'", user)


if __name__ == "__main__":
    unittest.main()
