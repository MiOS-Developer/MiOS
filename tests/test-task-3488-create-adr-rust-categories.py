#!/usr/bin/env python3
"""[build.native.categories] is registered as a projection of [rust.categories]."""
import unittest
from pathlib import Path

SSOT = Path(__file__).resolve().parent.parent / "usr/share/mios/mios.toml"


class RustCategoriesProjection(unittest.TestCase):
    def test_projection_registered_as_law_surface(self):
        self.assertIn('check = "check_rust_categories", output = "[build.native.categories',
                      SSOT.read_text())


if __name__ == "__main__":
    unittest.main()
