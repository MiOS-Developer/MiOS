#!/usr/bin/env python3
"""Task 3581: the Dev Containers engine is pinned to podman from the SSOT."""
import json, pathlib, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SURFACES = [".dotfiles/vscode/settings.json", ".dotfiles/code-server/settings.json"]


def pin(toml):
    return toml["dotfiles"]["vscode"]["container_engine"]


def drift(pins, settings):
    return {k: settings.get(k) for k, v in pins.items() if settings.get(k) != v}


class Pin(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
            cls.toml = tomllib.load(f)

    def test_ssot_pins_podman(self):
        c = pin(self.toml)
        self.assertEqual(c["engine"], "podman")
        self.assertEqual(c["settings"]["dev.containers.dockerPath"], "podman")

    def test_surfaces_match_ssot(self):
        pins = pin(self.toml)["settings"]
        for rel in SURFACES:
            text = (ROOT / rel).read_text()
            lines = [l for l in text.splitlines() if not l.lstrip().startswith("//")]
            self.assertEqual(drift(pins, json.loads("\n".join(lines))), {}, rel)

    def test_wslc_decision_recorded(self):
        c = pin(self.toml)
        self.assertIn("podman", c["wslc_decision"])
        joined = " ".join(c["wslc_missing"])
        for cap in ("--privileged", "--device", "systemd"):
            self.assertIn(cap, joined)

    def test_negative_docker_is_drift(self):
        pins = pin(self.toml)["settings"]
        bad = dict(pins, **{"dev.containers.dockerPath": "docker"})
        self.assertIn("dev.containers.dockerPath", drift(pins, bad))
        self.assertEqual(drift(pins, {}).keys(), pins.keys())


if __name__ == "__main__":
    unittest.main()
