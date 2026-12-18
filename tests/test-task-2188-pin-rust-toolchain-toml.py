#!/usr/bin/env python3
# AI-hint: Task 2188 gate: the SSOT toolchain pin and the generated rust-toolchain.toml carry clippy, rustfmt and llvm-tools-preview, and the build stage reads that same list.
# AI-related: rust-toolchain.toml, usr/share/mios/mios.toml, automation/55-native-build.sh
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REQUIRED = {"clippy", "rustfmt", "llvm-tools-preview"}


def ssot_pin(text):
    return tomllib.loads(text)["build"]["toolchain"]


def file_pin(text):
    return tomllib.loads(text)["toolchain"]


def missing(components):
    return REQUIRED - set(components)


def render(channel, components):
    listed = ", ".join(f'"{c}"' for c in components)
    return f'[toolchain]\nchannel = "{channel}"\ncomponents = [{listed}]\n'


class ToolchainPin(unittest.TestCase):
    def setUp(self):
        self.ssot = ssot_pin((ROOT / "usr/share/mios/mios.toml").read_text())
        self.pin = file_pin((ROOT / "rust-toolchain.toml").read_text())

    def test_ssot_has_llvm_tools(self):
        self.assertEqual(missing(self.ssot["components"]), set())

    def test_generated_file_has_llvm_tools(self):
        self.assertEqual(missing(self.pin["components"]), set())

    def test_file_matches_ssot(self):
        self.assertEqual(self.pin["channel"], self.ssot["channel"])
        self.assertEqual(self.pin["components"], self.ssot["components"])

    def test_channel_is_set_not_empty(self):
        self.assertTrue(self.pin["channel"].strip())

    def test_build_stage_reads_ssot_components(self):
        s = (ROOT / "automation/55-native-build.sh").read_text()
        self.assertIn("get build.toolchain components", s)
        self.assertIn("--default-toolchain \"$channel\"", s)

    # negative cases
    def test_negative_missing_llvm_tools_detected(self):
        self.assertEqual(missing(["clippy", "rustfmt"]), {"llvm-tools-preview"})

    def test_negative_missing_clippy_detected(self):
        self.assertEqual(missing(["rustfmt", "llvm-tools-preview"]), {"clippy"})

    def test_negative_stale_file_differs_from_render(self):
        stale = render("stable", ["clippy", "rustfmt"])
        fresh = file_pin(render("stable", self.ssot["components"]))
        self.assertNotEqual(file_pin(stale)["components"], fresh["components"])


if __name__ == "__main__":
    unittest.main()
