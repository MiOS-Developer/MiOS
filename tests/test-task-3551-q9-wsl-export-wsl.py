#!/usr/bin/env python3
"""task_3551: the SSOT defines the WSL boot test ([testing.boot_wsl])."""
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CFG = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def section():
    return CFG.get("testing", {}).get("boot_wsl", {})


class BootWsl(unittest.TestCase):
    def test_section_present_and_targets_wsl2_format(self):
        self.assertEqual(section().get("format"), "wsl2")
        self.assertIn("wsl2", CFG["deploy"]["formats"])

    def test_install_paths_cover_both_contracts(self):
        flat = [" ".join(c) for c in section().get("install", [])]
        self.assertTrue(any("--install --from-file {artifact}" in c for c in flat))
        self.assertTrue(any("--import {distro}" in c for c in flat))

    def test_commands_use_known_placeholders(self):
        for cmd in section()["install"] + [section()["run"], section()["cleanup"]]:
            self.assertTrue(all(isinstance(a, str) for a in cmd))
        self.assertIn("{probe}", section()["run"])

    def test_probes_accept_running_or_degraded_only(self):
        first = section()["probes"][0]
        self.assertIn("is-system-running", first)
        self.assertIn("running|degraded", first)
        self.assertIn("exit 1", first)  # any other state fails

    def test_no_disk_only_probes(self):
        # no bootc deployment or greenboot inside a WSL guest
        for p in section().get("probes", []):
            self.assertNotIn("bootc", p)
            self.assertNotIn("greenboot", p)

    def test_negative_planted_unit_is_not_a_listed_probe(self):
        # a probe for a unit that does not exist must be what fails the test:
        # the set contains no such probe, so adding one is the planted failure.
        self.assertFalse(any("mios-no-such-unit" in p for p in section().get("probes", [])))
        self.assertTrue(section().get("probes"), "empty probes assert nothing")


if __name__ == "__main__":
    unittest.main()
